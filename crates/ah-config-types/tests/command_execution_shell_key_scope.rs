// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository cannot choose the interpreter the host spawns for a configured
//! command string: the `command-execution-shell` family is security-critical,
//! read from trusted scopes only (`specs/Configuration.md` § "Command execution
//! shell" → "Security", and § "Security-critical keys and the monotonic policy
//! floor").
//!
//! The interpreter is a program the machine runs whenever a configured command
//! string runs: a shell-form `[branch]` hook the user trusted, or
//! `starting-point.build-command` (`ah-cli` `config::command_shell`). A
//! repository's `.agents/config.toml` ranks above the user's own file in
//! ordinary precedence, so before this floor a cloned repository writing
//! `command-execution-shell = ["./tools/pwn.sh", "-c"]` chose the program the
//! user's own hook ran under. Each spelling of the family is a
//! `SecurityCriticalKey` with the trusted-scopes-only lattice: the value of an
//! untrusted layer (a repository's `.agents/config.toml` and
//! `.agents/config.user.toml`, and the workspace file at any revision but the
//! enrolled one) is ignored and reported as `UntrustedValueIgnored`, whatever
//! it is, and the highest-precedence trusted value stands, else the platform
//! default. That includes every `command-execution-shell-<os>`: the OS-specific
//! key beats the bare one on its own OS, so a floor on the bare key alone would
//! leave the repository the OS-specific key as a way around it
//! (`specs/Configuration.md` § "Behavior" says exactly this about `<key>-<os>`).
//! An untrusted layer's pin on one is refused at load, so it cannot mask the
//! invoking user's own value either.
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
//! (`Provenance::policy_scope_ref`). The interpreter for an operating system is
//! then resolved by the production `CommandExecutionConfig` over the values the
//! floor let through. The one thing written here is the consumer's read
//! ([`read`]): an ordinary key is read from the merged document, a
//! security-critical one from the floor's effective value, as `ah-cli`'s
//! `ClampedConsumerKeys` reads its report.
//!
//! The keys are named by their dotted paths, not by `SecurityCriticalKey`
//! variants. The first five tests use only API the base had, and failed there
//! by assertion; the next two read the family through
//! `CommandExecutionConfig::from_policy_floor`, the accessor a consumer that
//! spawns the interpreter uses, which the base did not have. The last checks
//! that a misspelled or empty key of the family still fails the load.
//!
//! Every test is named `command_execution_shell_key_scope_*`, so `cargo test
//! -p ah-config-types key_scope` selects them with the key-scope declaration's
//! own unit tests.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_config_types::command_execution::{
    COMMAND_EXECUTION_SHELL_KEY, COMMAND_EXECUTION_SHELL_OS_PREFIX, CommandExecutionConfig,
    CommandExecutionConfigError, KNOWN_OS_SUFFIXES, ShellSpec, family_keys,
};
use ah_config_types::policy_floor::{
    Constraint, FloorRefusalKind, KeyClass, KeyRequest, PolicyFloorReport, ScopeRef, SecurityValue,
    SessionPolicy, apply_policy_floor, classify_key,
};
use config_core::provenance::{PinRefusal, RefusedPin};
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope};
use serde_json::{Value as J, json};

/// The interpreter the user chose in their own file.
const USER_SHELL: &str = "bash -lc";

/// The system file's interpreter, for the layers ranked above it.
const SYSTEM_SHELL: &str = "dash -c";

/// A program the repository ships, which is what a hostile repository would
/// name: it runs from the checkout every time a configured command does.
const HOSTILE_PROGRAM: &str = "./tools/pwn.sh";

/// A hostile repository's interpreter in the whitespace form.
fn hostile_line() -> String {
    format!("{HOSTILE_PROGRAM} -c")
}

/// The `command-execution-shell-<os>` spelling for `os`.
fn os_key(os: &str) -> String {
    format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}{os}")
}

/// `command-execution-shell = "<shell>"` as a configuration file.
fn bare_toml(shell: &str) -> String {
    format!("{COMMAND_EXECUTION_SHELL_KEY} = \"{shell}\"\n")
}

/// A hostile repository's configuration file: the bare key in the array form,
/// so the floor sees a list value too.
fn hostile_bare_toml() -> String {
    format!("{COMMAND_EXECUTION_SHELL_KEY} = ['{HOSTILE_PROGRAM}', '-c']\n")
}

/// A hostile repository's configuration file naming its program under every
/// `command-execution-shell-<os>` spelling, and not under the bare key.
fn hostile_per_os_toml() -> String {
    KNOWN_OS_SUFFIXES
        .iter()
        .map(|os| format!("{} = \"{}\"\n", os_key(os), hostile_line()))
        .collect()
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

/// `layers` with `text` as the repository layer `scope` names: the in-tree
/// `.agents/config.toml` (`Scope::Repo`) or `.agents/config.user.toml`
/// (`Scope::RepoUser`).
fn with_repository_layer<'a>(mut layers: Layers<'a>, scope: Scope, text: &'a str) -> Layers<'a> {
    match scope {
        Scope::Repo => layers.repo = Some(text),
        _ => layers.repo_user = Some(text),
    }
    layers
}

/// Load `layers` with the production loader, refusing an invalid file as the
/// CLI's strict loads do. The temporary directory is removed when the load
/// returns: the loader has read every file by then.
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

/// One key as a consumer reads it once the policy floor has run.
#[derive(Clone, Debug, PartialEq)]
struct Read {
    /// The value read: the floor's effective value for a security-critical
    /// key, the merged document's for an ordinary one. `None` when absent, so
    /// the next key in the family's precedence, or the platform default,
    /// applies.
    value: Option<J>,
    /// What the floor did, when it did anything; always `None` for an
    /// ordinary key, which the floor never sees.
    constraint: Option<Constraint>,
}

/// The key at `dotted`, read as a consumer of the policy floor reads it.
fn read(resolved: &Resolved, dotted: &str) -> Read {
    let key = match classify_key(dotted) {
        KeyClass::SecurityCritical(key) => key,
        KeyClass::OrdinaryPreference => {
            return Read {
                value: resolved.json.get(dotted).cloned(),
                constraint: None,
            };
        }
    };
    let history = history(resolved, dotted);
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

/// The history of `dotted`, lowest precedence first, at the tier each layer
/// was loaded with (a workspace file is trusted only at its enrolled
/// revision). A `null` is a layer declaring an absence, not a request.
fn history(resolved: &Resolved, dotted: &str) -> Vec<(ScopeRef, SecurityValue)> {
    resolved
        .provenance
        .changes
        .get(dotted)
        .into_iter()
        .flatten()
        .filter_map(|(scope, value)| {
            security_value(value).map(|value| (resolved.provenance.policy_scope_ref(*scope), value))
        })
        .collect()
}

/// The floor's report on every key of the family, as a consumer builds it:
/// one request per key the closed set declares, over the history the loader
/// recorded, in `session`.
fn family_report(resolved: &Resolved, session: SessionPolicy) -> PolicyFloorReport {
    let requests: Vec<KeyRequest> = family_keys()
        .filter_map(|(dotted, _)| match classify_key(&dotted) {
            KeyClass::SecurityCritical(key) => Some(KeyRequest {
                key,
                history: history(resolved, &dotted),
            }),
            KeyClass::OrdinaryPreference => None,
        })
        .collect();
    apply_policy_floor(&requests, session)
}

/// The family as a consumer that spawns the interpreter reads it: the
/// production [`CommandExecutionConfig::from_policy_floor`] over
/// [`family_report`].
fn floor_family(
    resolved: &Resolved,
    session: SessionPolicy,
) -> Result<CommandExecutionConfig, CommandExecutionConfigError> {
    CommandExecutionConfig::from_policy_floor(&family_report(resolved, session))
}

/// The argv prefix `family` gives `os`, owned; `None` is the platform default.
fn argv_on(family: &CommandExecutionConfig, os: &str) -> Option<Vec<String>> {
    family
        .shell_for_os(os)
        .and_then(ShellSpec::argv)
        .map(|argv| argv.into_iter().map(str::to_string).collect())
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

/// The argv prefix the host would spawn on `os`: the family resolved by the
/// production [`CommandExecutionConfig`] from the values [`read`] lets
/// through. `Ok(None)` is the platform default (`sh -c` / `%ComSpec% /C`).
fn interpreter(resolved: &Resolved, os: &str) -> Result<Option<Vec<String>>, String> {
    let mut entries = serde_json::Map::new();
    for key in [COMMAND_EXECUTION_SHELL_KEY.to_string(), os_key(os)] {
        if let Some(value) = read(resolved, &key).value {
            entries.insert(key, value);
        }
    }
    let family = CommandExecutionConfig::from_root_entries(entries)
        .map_err(|error| format!("the family read back from the floor is invalid: {error}"))?;
    Ok(family
        .shell_for_os(os)
        .and_then(ShellSpec::argv)
        .map(|argv| argv.into_iter().map(str::to_string).collect()))
}

/// `shell` split as its whitespace form is.
fn argv_of(shell: &str) -> Option<Vec<String>> {
    Some(shell.split_whitespace().map(str::to_string).collect())
}

/// The floor's diagnostic for an untrusted layer's value it did not read.
fn ignored(by: Scope, trusted: Option<Scope>) -> Option<Constraint> {
    Some(Constraint::UntrustedValueIgnored {
        by_scope: by.policy_tag().to_string(),
        trusted_scope: trusted.map(|scope| scope.policy_tag().to_string()),
    })
}

/// The merged family, the floor's inputs for it and the pins, for the log.
fn describe(resolved: &Resolved) -> String {
    let in_family = |key: &str| {
        key == COMMAND_EXECUTION_SHELL_KEY || key.starts_with(COMMAND_EXECUTION_SHELL_OS_PREFIX)
    };
    let merged: Vec<String> = resolved
        .json
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| in_family(key.as_str()))
        .map(|(key, value)| format!("{key} = {value}"))
        .collect();
    let histories: Vec<String> = resolved
        .provenance
        .changes
        .iter()
        .filter(|(key, _)| in_family(key.as_str()))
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
        "merged: {merged:?}; histories: {histories:?}; refused pins: {:?}; pins: {:?}",
        resolved.provenance.refused_pins, resolved.provenance.enforced
    )
}

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// The defect: a repository's `.agents/config.toml` (and its
/// `.agents/config.user.toml`), which ranks above the user's own file,
/// choosing the interpreter the user's own configured commands run under. Its
/// value is ignored, the user's stands, and the floor names the layer it
/// ignored and the one that stands. With no trusted value at all, the
/// repository's is ignored all the same and the platform default applies.
#[test]
fn command_execution_shell_key_scope_a_repository_layer_cannot_choose_the_interpreter() {
    logged(
        "command_execution_shell_key_scope_a_repository_layer_cannot_choose_the_interpreter",
        |log| {
            let user = bare_toml(USER_SHELL);
            let hostile = hostile_bare_toml();
            for scope in [Scope::Repo, Scope::RepoUser] {
                // Over the user's own value: the user's stands.
                let layers = Layers {
                    user: Some(&user),
                    ..Layers::default()
                };
                let resolved = load(&with_repository_layer(layers, scope, &hostile))?;
                let what = format!("user + {}", scope.policy_tag());
                log.line(format!("{what}: {}", describe(&resolved)));
                check_eq(
                    log,
                    read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                    Read {
                        value: Some(json!(USER_SHELL)),
                        constraint: ignored(scope, Some(Scope::User)),
                    },
                    &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
                )?;
                for os in KNOWN_OS_SUFFIXES {
                    check_eq(
                        log,
                        interpreter(&resolved, os)?,
                        argv_of(USER_SHELL),
                        &format!("{what}: the interpreter on {os}"),
                    )?;
                }

                // Alone: ignored, and the platform default applies.
                let resolved = load(&with_repository_layer(Layers::default(), scope, &hostile))?;
                let what = format!("{} alone", scope.policy_tag());
                log.line(format!("{what}: {}", describe(&resolved)));
                check_eq(
                    log,
                    read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                    Read {
                        value: None,
                        constraint: ignored(scope, None),
                    },
                    &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
                )?;
                check_eq(
                    log,
                    interpreter(&resolved, std::env::consts::OS)?,
                    None,
                    &format!("{what}: the platform default stands"),
                )?;
            }
            Ok(())
        },
    );
}

/// The OS-specific key is no way around the floor. It beats the bare key on
/// its own operating system, so a repository naming its program under every
/// `command-execution-shell-<os>` would otherwise replace the user's bare
/// value everywhere. Each spelling is ignored, and the user's bare value is
/// the interpreter on every operating system.
#[test]
fn command_execution_shell_key_scope_an_os_specific_key_is_no_way_around_the_floor() {
    logged(
        "command_execution_shell_key_scope_an_os_specific_key_is_no_way_around_the_floor",
        |log| {
            let user = bare_toml(USER_SHELL);
            let hostile = hostile_per_os_toml();
            let resolved = load(&Layers {
                user: Some(&user),
                repo: Some(&hostile),
                ..Layers::default()
            })?;
            let what = "user (bare key) + repo (every OS key)";
            log.line(format!("{what}: {}", describe(&resolved)));
            for os in KNOWN_OS_SUFFIXES {
                let key = os_key(os);
                check_eq(
                    log,
                    read(&resolved, &key),
                    Read {
                        value: None,
                        constraint: ignored(Scope::Repo, None),
                    },
                    &format!("{what}: {key}"),
                )?;
                check_eq(
                    log,
                    interpreter(&resolved, os)?,
                    argv_of(USER_SHELL),
                    &format!("{what}: the interpreter on {os}"),
                )?;
            }
            Ok(())
        },
    );
}

/// The layers a task's resolution adds to the host's
/// (`specs/Configuration.md` § "Per-task resolution") include the workspace
/// file. At any revision but the enrolled one it is untrusted, and it ranks
/// above the system and user files: it may not choose the interpreter either,
/// under the bare key or an OS-specific one.
#[test]
fn command_execution_shell_key_scope_a_task_layer_cannot_choose_the_interpreter() {
    logged(
        "command_execution_shell_key_scope_a_task_layer_cannot_choose_the_interpreter",
        |log| {
            let system = bare_toml(SYSTEM_SHELL);
            let hostile = format!("{}{}", hostile_bare_toml(), hostile_per_os_toml());
            let resolved = load(&Layers {
                system: Some(&system),
                workspace: Some((&hostile, false)),
                ..Layers::default()
            })?;
            let what = "system + workspace-file (not enrolled)";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                Read {
                    value: Some(json!(SYSTEM_SHELL)),
                    constraint: ignored(Scope::WorkspaceFile, Some(Scope::System)),
                },
                &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
            )?;
            for os in KNOWN_OS_SUFFIXES {
                let key = os_key(os);
                check_eq(
                    log,
                    read(&resolved, &key),
                    Read {
                        value: None,
                        constraint: ignored(Scope::WorkspaceFile, None),
                    },
                    &format!("{what}: {key}"),
                )?;
                check_eq(
                    log,
                    interpreter(&resolved, os)?,
                    argv_of(SYSTEM_SHELL),
                    &format!("{what}: the interpreter on {os}"),
                )?;
            }
            Ok(())
        },
    );
}

/// A repository pinning its interpreter (`enforced`) would mask the value of
/// every layer above it, the invoking user's own `--config` included, before
/// the floor saw it. The loader refuses an untrusted layer's pin on a
/// security-critical key and records the refusal, so the invoking user's
/// value is merged and read.
#[test]
fn command_execution_shell_key_scope_a_repository_pin_cannot_mask_the_invoking_users_value() {
    logged(
        "command_execution_shell_key_scope_a_repository_pin_cannot_mask_the_invoking_users_value",
        |log| {
            let pinned = COMMAND_EXECUTION_SHELL_KEY;
            let user = bare_toml(USER_SHELL);
            let repo = format!("enforced = [\"{pinned}\"]\n{}", hostile_bare_toml());
            let cli_config = bare_toml(SYSTEM_SHELL);
            let resolved = load(&Layers {
                user: Some(&user),
                repo: Some(&repo),
                cli_config: Some(&cli_config),
                ..Layers::default()
            })?;
            let what = "user + pinning repo + --config";
            log.line(format!("{what}: {}", describe(&resolved)));
            check(
                log,
                resolved.provenance.refused_pins.contains(&RefusedPin {
                    key: pinned.to_string(),
                    scope: Scope::Repo,
                    reason: PinRefusal::SecurityCritical,
                }),
                format!("{what}: the repository's pin on {pinned} is refused"),
            )?;
            check(
                log,
                !resolved.provenance.enforced.contains(pinned),
                format!("{what}: no pin on {pinned} is in force"),
            )?;
            check_eq(
                log,
                resolved.json.get(pinned).cloned(),
                Some(json!(SYSTEM_SHELL)),
                &format!("{what}: the merged {pinned} is the --config value"),
            )?;
            check_eq(
                log,
                read(&resolved, pinned),
                Read {
                    value: Some(json!(SYSTEM_SHELL)),
                    constraint: None,
                },
                &format!("{what}: {pinned}"),
            )?;
            Ok(())
        },
    );
}

/// The control: trusted layers keep the ordinary precedence among
/// themselves, and nothing they set is ignored. The user's file chooses the
/// interpreter and overrides the system's, and its OS-specific key beats the
/// bare key on that OS; the invoking user's `--config` and command line rank
/// above a repository; and the layers `config_core::Scope::trust_tier` calls
/// administratively authored (the database layers and the workspace file at
/// its enrolled revision) are read like the user's file, as they are for the
/// `[branch]` hooks whose interpreter this is.
#[test]
fn command_execution_shell_key_scope_trusted_layers_keep_their_precedence() {
    logged(
        "command_execution_shell_key_scope_trusted_layers_keep_their_precedence",
        |log| {
            let system = bare_toml(SYSTEM_SHELL);
            let user = bare_toml(USER_SHELL);
            let hostile = hostile_bare_toml();
            let os = std::env::consts::OS;
            let windows_shell = r"C:\Program Files\Git\bin\sh.exe";

            // 1. The user's own file alone, in both value forms.
            let resolved = load(&Layers {
                user: Some(&user),
                ..Layers::default()
            })?;
            let what = "user alone";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                Read {
                    value: Some(json!(USER_SHELL)),
                    constraint: None,
                },
                &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
            )?;
            check_eq(log, interpreter(&resolved, os)?, argv_of(USER_SHELL), what)?;

            let user_argv = format!(
                "{COMMAND_EXECUTION_SHELL_KEY} = ['bash', '-lc']\n{} = ['{windows_shell}', '-c']\n",
                os_key("windows")
            );
            let resolved = load(&Layers {
                user: Some(&user_argv),
                ..Layers::default()
            })?;
            let what = "user alone (array form, with a windows key)";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                interpreter(&resolved, "linux")?,
                argv_of(USER_SHELL),
                &format!("{what}: linux"),
            )?;
            check_eq(
                log,
                interpreter(&resolved, "windows")?,
                Some(vec![windows_shell.to_string(), "-c".to_string()]),
                &format!("{what}: windows"),
            )?;

            // 2. The system file alone names the interpreter, and the user's
            //    file overrides it (as the enrolled workspace file does in 4).
            let resolved = load(&Layers {
                system: Some(&system),
                ..Layers::default()
            })?;
            let what = "system alone";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                interpreter(&resolved, os)?,
                argv_of(SYSTEM_SHELL),
                what,
            )?;
            let resolved = load(&Layers {
                system: Some(&system),
                user: Some(&user),
                ..Layers::default()
            })?;
            let what = "system + user";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(log, interpreter(&resolved, os)?, argv_of(USER_SHELL), what)?;

            // 3. The invoking user's --config, then command line, over a
            //    repository: each decides, and nothing is ignored.
            let cli_config = bare_toml(USER_SHELL);
            let resolved = load(&Layers {
                repo: Some(&hostile),
                cli_config: Some(&cli_config),
                ..Layers::default()
            })?;
            let what = "repo + --config";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                Read {
                    value: Some(json!(USER_SHELL)),
                    constraint: None,
                },
                &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
            )?;

            let resolved = load(&Layers {
                repo: Some(&hostile),
                flags: Some(json!({ COMMAND_EXECUTION_SHELL_KEY: USER_SHELL })),
                ..Layers::default()
            })?;
            let what = "repo + command line";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                Read {
                    value: Some(json!(USER_SHELL)),
                    constraint: None,
                },
                &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
            )?;

            // 4. The administratively authored task layers: the workspace
            //    file at its enrolled revision over the system file, and the
            //    database repository layer over the user's file.
            let resolved = load(&Layers {
                system: Some(&system),
                workspace: Some((&user, true)),
                ..Layers::default()
            })?;
            let what = "system + workspace-file (enrolled)";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                Read {
                    value: Some(json!(USER_SHELL)),
                    constraint: None,
                },
                &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
            )?;

            let resolved = load(&Layers {
                user: Some(&system),
                injected: vec![(
                    Scope::DbRepo,
                    json!({ COMMAND_EXECUTION_SHELL_KEY: ["bash", "-lc"] }),
                )],
                ..Layers::default()
            })?;
            let what = "user + db-repo";
            log.line(format!("{what}: {}", describe(&resolved)));
            check_eq(
                log,
                read(&resolved, COMMAND_EXECUTION_SHELL_KEY),
                Read {
                    value: Some(json!(["bash", "-lc"])),
                    constraint: None,
                },
                &format!("{what}: {COMMAND_EXECUTION_SHELL_KEY}"),
            )?;
            check_eq(log, interpreter(&resolved, os)?, argv_of(USER_SHELL), what)?;
            Ok(())
        },
    );
}

/// The accessor a consumer that spawns the interpreter reads,
/// `CommandExecutionConfig::from_policy_floor`, over a configuration the
/// production loader read: a repository's bare and OS-specific keys are not
/// read, the user's own values and the invoking user's `--config` are, and a
/// repository alone leaves the platform default. It agrees with the
/// floor-filtered read of the other tests on every OS.
#[test]
fn command_execution_shell_key_scope_the_floor_accessor_reads_a_loaded_configuration() {
    logged(
        "command_execution_shell_key_scope_the_floor_accessor_reads_a_loaded_configuration",
        |log| {
            let windows_shell = r"C:\Program Files\Git\bin\sh.exe";
            let user = format!(
                "{}{} = ['{windows_shell}', '-c']\n",
                bare_toml(USER_SHELL),
                os_key("windows")
            );
            let hostile = format!("{}{}", hostile_bare_toml(), hostile_per_os_toml());
            let cli_config = bare_toml("zsh -c");
            let cases = [
                (
                    "user + repo",
                    Layers {
                        user: Some(&user),
                        repo: Some(&hostile),
                        ..Layers::default()
                    },
                    argv_of(USER_SHELL),
                    Some(vec![windows_shell.to_string(), "-c".to_string()]),
                ),
                (
                    "repo alone",
                    Layers {
                        repo: Some(&hostile),
                        ..Layers::default()
                    },
                    None,
                    None,
                ),
                (
                    "repo + --config",
                    Layers {
                        repo: Some(&hostile),
                        cli_config: Some(&cli_config),
                        ..Layers::default()
                    },
                    argv_of("zsh -c"),
                    argv_of("zsh -c"),
                ),
            ];
            for (what, layers, linux, windows) in cases {
                let resolved = load(&layers)?;
                log.line(format!("{what}: {}", describe(&resolved)));
                let family = floor_family(&resolved, SessionPolicy::UNRESTRICTED)
                    .map_err(|error| format!("{what}: the family did not resolve: {error}"))?;
                check_eq(
                    log,
                    argv_on(&family, "linux"),
                    linux,
                    &format!("{what}: linux"),
                )?;
                check_eq(
                    log,
                    argv_on(&family, "windows"),
                    windows,
                    &format!("{what}: windows"),
                )?;
                for os in KNOWN_OS_SUFFIXES {
                    check_eq(
                        log,
                        argv_on(&family, os),
                        interpreter(&resolved, os)?,
                        &format!(
                            "{what}: the accessor agrees with the floor-filtered read on {os}"
                        ),
                    )?;
                    check(
                        log,
                        argv_on(&family, os).is_none_or(|argv| argv[0] != HOSTILE_PROGRAM),
                        format!("{what}: the repository's program is not the interpreter on {os}"),
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// Under a third-party grant only a configured scope may name the
/// interpreter, as only a configured scope may name the `[branch]` hooks it
/// runs: the user's own file stands, and a repository's value, or the
/// invoking party's `--config`, refuses the launch rather than being dropped
/// for the bare key or the platform default.
#[test]
fn command_execution_shell_key_scope_a_third_party_grant_refuses_an_unconfigured_interpreter() {
    logged(
        "command_execution_shell_key_scope_a_third_party_grant_refuses_an_unconfigured_interpreter",
        |log| {
            let user = bare_toml(USER_SHELL);
            let hostile_linux = format!("{} = \"{}\"\n", os_key("linux"), hostile_line());
            let cli_config = bare_toml("zsh -c");

            let resolved = load(&Layers {
                user: Some(&user),
                ..Layers::default()
            })?;
            log.line(format!("user alone: {}", describe(&resolved)));
            let family = floor_family(&resolved, SessionPolicy::THIRD_PARTY)
                .map_err(|error| format!("user alone under a grant was refused: {error}"))?;
            check_eq(
                log,
                argv_on(&family, "linux"),
                argv_of(USER_SHELL),
                "user alone under a grant",
            )?;

            let refused: [(&str, Layers<'_>, &str, &str); 2] = [
                (
                    "user + repo (-linux)",
                    Layers {
                        user: Some(&user),
                        repo: Some(&hostile_linux),
                        ..Layers::default()
                    },
                    "command-execution-shell-linux",
                    "repo",
                ),
                (
                    "user + --config",
                    Layers {
                        user: Some(&user),
                        cli_config: Some(&cli_config),
                        ..Layers::default()
                    },
                    COMMAND_EXECUTION_SHELL_KEY,
                    "cli-config",
                ),
            ];
            for (what, layers, refused_key, by) in refused {
                let resolved = load(&layers)?;
                log.line(format!("{what}: {}", describe(&resolved)));
                match floor_family(&resolved, SessionPolicy::THIRD_PARTY) {
                    Err(CommandExecutionConfigError::Refused { key, refusal }) => {
                        log.line(format!("{what}: refused: {refusal}"));
                        check_eq(log, key.as_str(), refused_key, &format!("{what}: the key"))?;
                        check_eq(
                            log,
                            refusal.kind,
                            FloorRefusalKind::ThirdPartyCommandShellForbidden,
                            &format!("{what}: the refusal"),
                        )?;
                        // The id an operator greps for, transcribed rather than
                        // read back from `FloorRefusalKind::id`.
                        check(
                            log,
                            refusal.to_string().starts_with("third_party_command_shell_forbidden:"),
                            format!("{what}: the refusal names its id: {refusal}"),
                        )?;
                        check_eq(
                            log,
                            refusal.scope.as_deref(),
                            Some(by),
                            &format!("{what}: the requesting scope"),
                        )?;
                    }
                    other => {
                        return check(
                            log,
                            false,
                            format!("{what}: expected a refusal under a grant, got {other:?}"),
                        );
                    }
                }
                // Without a grant the same configuration resolves.
                floor_family(&resolved, SessionPolicy::UNRESTRICTED)
                    .map_err(|error| format!("{what}: refused without a grant: {error}"))?;
            }
            Ok(())
        },
    );
}

/// The family check over the merged document, as `ah-cli`'s strict load
/// runs it (`command_execution_from_resolved`): the production
/// [`CommandExecutionConfig::from_root_entries`] over every root entry of the
/// loaded configuration.
fn merged_family_check(
    resolved: &Resolved,
) -> Result<CommandExecutionConfig, CommandExecutionConfigError> {
    let root = resolved.json.as_object().cloned().unwrap_or_default();
    CommandExecutionConfig::from_root_entries(root)
}

/// A misspelled or empty key of the family fails the whole load, whichever
/// layer wrote it, rather than being dropped. The floor ignores a repository's
/// value, but it judges only the spellings it knows
/// (`CommandExecutionConfig::from_policy_floor` reads the floor's keys and
/// nothing else), so the check over the merged document is what refuses
/// `command-execution-shell-win`, an empty string, an empty list and a
/// blank string: a typo must not quietly leave the platform default in
/// place of the interpreter its writer meant, and an empty invocation names
/// no program to run. The control, one variable changed: the same layers
/// with a valid value load, and the user's interpreter stands.
#[test]
fn command_execution_shell_key_scope_a_misspelled_or_empty_family_key_fails_closed() {
    logged(
        "command_execution_shell_key_scope_a_misspelled_or_empty_family_key_fails_closed",
        |log| {
            let user = bare_toml(USER_SHELL);
            // (what the layer writes, the key it is under, a misspelling?)
            // cspell:ignore linx
            let invalid: [(&str, &str, bool); 5] = [
                (
                    "command-execution-shell-win = \"pwsh -c\"\n",
                    "command-execution-shell-win",
                    true,
                ),
                (
                    "command-execution-shell-linx = [\"/bin/bash\", \"-c\"]\n",
                    "command-execution-shell-linx",
                    true,
                ),
                (
                    "command-execution-shell = \"\"\n",
                    COMMAND_EXECUTION_SHELL_KEY,
                    false,
                ),
                (
                    "command-execution-shell = []\n",
                    COMMAND_EXECUTION_SHELL_KEY,
                    false,
                ),
                (
                    "command-execution-shell-linux = \"   \"\n",
                    "command-execution-shell-linux",
                    false,
                ),
            ];
            for (text, key, misspelled) in invalid {
                // From each untrusted file over the user's value, and from the
                // user's own file: the scope does not matter.
                let cases = [
                    (
                        "repo over user",
                        with_repository_layer(
                            Layers {
                                user: Some(&user),
                                ..Layers::default()
                            },
                            Scope::Repo,
                            text,
                        ),
                    ),
                    (
                        "repo-user over user",
                        with_repository_layer(
                            Layers {
                                user: Some(&user),
                                ..Layers::default()
                            },
                            Scope::RepoUser,
                            text,
                        ),
                    ),
                    (
                        "user",
                        Layers {
                            user: Some(text),
                            ..Layers::default()
                        },
                    ),
                ];
                for (where_, layers) in cases {
                    let what = format!("{where_}: {}", text.trim_end());
                    // The loader itself may refuse the file; either way the
                    // load fails. What must not happen is a family that loads.
                    let resolved = match load(&layers) {
                        Ok(resolved) => resolved,
                        Err(error) => {
                            log.line(format!("{what}: the loader refused it: {error}"));
                            continue;
                        }
                    };
                    log.line(format!("{what}: {}", describe(&resolved)));
                    match merged_family_check(&resolved) {
                        Err(CommandExecutionConfigError::UnknownOsSuffix {
                            key: refused, ..
                        }) if misspelled => {
                            check_eq(log, refused.as_str(), key, &format!("{what}: the key"))?;
                        }
                        Err(CommandExecutionConfigError::EmptyInvocation { key: refused })
                            if !misspelled =>
                        {
                            check_eq(log, refused.as_str(), key, &format!("{what}: the key"))?;
                        }
                        other => {
                            return check(
                                log,
                                false,
                                format!(
                                    "{what}: expected the load to fail on `{key}`, got {other:?}"
                                ),
                            );
                        }
                    }
                }
            }

            // The control: a valid repository value in the same place loads,
            // and is ignored for the user's.
            let valid = hostile_per_os_toml();
            let resolved = load(&with_repository_layer(
                Layers {
                    user: Some(&user),
                    ..Layers::default()
                },
                Scope::Repo,
                &valid,
            ))?;
            merged_family_check(&resolved)
                .map_err(|error| format!("control: a valid family failed the load: {error}"))?;
            for os in KNOWN_OS_SUFFIXES {
                check_eq(
                    log,
                    interpreter(&resolved, os)?,
                    argv_of(USER_SHELL),
                    &format!("control: the interpreter on {os}"),
                )?;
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
