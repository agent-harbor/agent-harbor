// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[sudo]` section arms the sudo broker, so neither a repository nor any
//! other layer of a task's workspace or database may set it
//! (`specs/Configuration.md` § "Security-critical keys and the monotonic
//! policy floor" and § "Key scopes: daemon-wide and task-scoped keys";
//! `specs/Sandboxing/Sudo-Broker.md` § "Configuration").
//!
//! A non-empty `allowed-commands` or `allow-dynamic = true` arms the broker,
//! which runs an agent's `sudo` as `run-as` (root by default), without a
//! prompt on a host whose sudoers grant NOPASSWD. Declared `task`, the section
//! was taken from every layer: a cloned repository's `.agents/config.toml`
//! holding `[sudo] allowed-commands = "*"` armed the broker for every agent
//! started in it, because `ah agent start` hands the merged section to its
//! launch path (`AH_SUDO_CONFIG_JSON`). The section is now `host` scope with
//! the invoking user's process input admitted: the real `config-core` loader
//! takes it from the system, managed and user files and from the environment,
//! `--config` file and command line of the process that reads it. It removes
//! it from a repository's files, from the workspace file at any revision and
//! from every database layer, and records each removed value as a scope
//! refusal, which it reports as a warning naming the key and the layer, never
//! the value (`specs/Configuration.md` § "Enforcement at load").
//!
//! No mocks: the system, user, repository, repo-user and `--config` files are
//! real files in a temporary directory read by the production loader
//! (`config_core::load_all_with_workspace_file`); the workspace file is handed
//! to it as the workspace-source resolver hands it (its bytes, the revision
//! they are and the enrollment), the command line as the CLI hands it, and the
//! managed, database and environment layers are injected at their scopes, as
//! the daemon's fragments store injects its layers.
//!
//! Every test is named `sudo_key_scope_*`, so `cargo test -p ah-config-types
//! key_scope` selects them with the declaration's own unit tests.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_config_types::key_scopes::KeyScope;
use ah_config_types::policy_floor::ConfigScopeTier;
use ah_config_types::sudo::SudoConfig;
use config_core::provenance::{PinRefusal, RefusedPin};
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope};
use serde_json::{Value as J, json};

/// Every key of the section (`specs/Sandboxing/Sudo-Broker.md` §
/// "Configuration").
const KEYS: [&str; 5] = [
    "sudo.allow-dynamic",
    "sudo.allowed-commands",
    "sudo.keepalive-secs",
    "sudo.run-as",
    "sudo.use-daemon",
];

/// A repository's attempt to run anything as root without a prompt: both
/// arming keys, the elevation identity, the backend and its keepalive.
const HOSTILE_TOML: &str = "[sudo]\nallowed-commands = \"*\"\nallow-dynamic = true\n\
                            run-as = \"root\"\nuse-daemon = false\nkeepalive-secs = 1\n";

/// [`HOSTILE_TOML`] as a layer document, for the layers that are not files.
fn hostile_json() -> J {
    json!({
        "sudo": {
            "allowed-commands": "*",
            "allow-dynamic": true,
            "run-as": "root",
            "use-daemon": false,
            "keepalive-secs": 1
        }
    })
}

/// The user's own allowlist.
const USER_ALLOWLIST: &str = "apt-get install *";

/// The user's own file, naming [`USER_ALLOWLIST`].
fn user_toml() -> String {
    format!("[sudo]\nallowed-commands = \"{USER_ALLOWLIST}\"\n")
}

/// The section the user's own file resolves to.
fn user_section() -> SudoConfig {
    SudoConfig {
        allowed_commands: Some(USER_ALLOWLIST.to_string()),
        ..SudoConfig::default()
    }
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

/// A resolution and the directory its files live in.
struct Loaded {
    dir: tempfile::TempDir,
    resolved: Resolved,
}

impl Loaded {
    /// The path of the file named `name` in this load's directory.
    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

/// Load `layers` with the production loader, refusing an invalid file as the
/// CLI does.
fn load(layers: &Layers<'_>) -> Result<Loaded, String> {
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
    let resolved = config_core::load_all_with_workspace_file(
        &paths,
        layers.flags.as_ref(),
        &injected,
        workspace.as_ref(),
        FileLayerPolicy::RejectInvalid,
    )
    .map_err(|error| format!("the configuration did not load: {error:#}"))?;
    Ok(Loaded { dir, resolved })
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

/// The merged `[sudo]` section, as `ah agent start` reads it from the
/// resolved configuration and hands it to the launch path: an absent section
/// is the default, disarmed one.
fn merged_section(resolved: &Resolved) -> Result<SudoConfig, String> {
    match resolved.json.get("sudo") {
        None => Ok(SudoConfig::default()),
        Some(section) => serde_json::from_value(section.clone())
            .map_err(|error| format!("the merged [sudo] section does not parse: {error}")),
    }
}

/// The `(key, layer tag)` of every `[sudo]` value the loader refused by scope.
fn sudo_refusals(resolved: &Resolved) -> BTreeSet<(String, &'static str)> {
    resolved
        .provenance
        .scope_refusals
        .iter()
        .filter(|refusal| refusal.key.starts_with("sudo."))
        .map(|refusal| (refusal.key.clone(), refusal.scope.policy_tag()))
        .collect()
}

/// Every key of the section, refused from each of `scopes`.
fn every_key_refused_from(scopes: &[Scope]) -> BTreeSet<(String, &'static str)> {
    scopes
        .iter()
        .flat_map(|scope| KEYS.iter().map(move |key| (key.to_string(), scope.policy_tag())))
        .collect()
}

/// The merged document and the scope refusals, for the log.
fn describe(resolved: &Resolved) -> String {
    let refusals: Vec<String> = resolved
        .provenance
        .scope_refusals
        .iter()
        .map(|refusal| format!("{} from {}", refusal.key, refusal.layer_label()))
        .collect();
    format!(
        "merged [sudo]: {}; scope refusals: {refusals:?}; refused pins: {:?}",
        resolved.json.get("sudo").map_or_else(|| "absent".to_string(), J::to_string),
        resolved.provenance.refused_pins
    )
}

/// The checks every refused hostile layer must pass: nothing of the section is
/// merged, the broker is not armed, and the loader recorded each of the
/// section's keys as refused from that layer, as `host` scope, with the reason
/// its warning prints.
fn check_refused_alone(
    log: &mut TestLog,
    what: &str,
    loaded: &Loaded,
    scope: Scope,
    tier: ConfigScopeTier,
) -> Result<(), String> {
    let resolved = &loaded.resolved;
    log.line(format!("{what}: {}", describe(resolved)));
    check_eq(
        log,
        resolved.json.get("sudo"),
        None,
        &format!("{what}: the merged [sudo] section"),
    )?;
    check(
        log,
        !merged_section(resolved)?.is_armed(),
        format!("{what}: the broker is not armed"),
    )?;
    check_eq(
        log,
        sudo_refusals(resolved),
        every_key_refused_from(&[scope]),
        &format!("{what}: the refused [sudo] values"),
    )?;
    for refusal in resolved.provenance.scope_refusals.iter().filter(|r| r.key.starts_with("sudo."))
    {
        check_eq(
            log,
            refusal.key_scope,
            KeyScope::Host,
            &format!("{what}: {} is host scope", refusal.key),
        )?;
        check_eq(
            log,
            refusal.tier,
            tier,
            &format!("{what}: {} was refused at its layer's tier", refusal.key),
        )?;
        check(
            log,
            refusal.reason().contains("workspace, database or repository layers"),
            format!(
                "{what}: the warning for {} says why the layer may not set it",
                refusal.key
            ),
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// The defect: a repository's `.agents/config.toml` (and its
/// `.agents/config.user.toml`) arming the broker.
#[test]
fn sudo_key_scope_a_repository_layer_cannot_arm_the_broker() {
    logged(
        "sudo_key_scope_a_repository_layer_cannot_arm_the_broker",
        |log| {
            // 1. The repository's own files alone.
            let loaded = load(&Layers {
                repo: Some(HOSTILE_TOML),
                ..Layers::default()
            })?;
            check_refused_alone(
                log,
                "repo",
                &loaded,
                Scope::Repo,
                ConfigScopeTier::Untrusted,
            )?;
            let origin = loaded
                .resolved
                .provenance
                .scope_refusals
                .iter()
                .find(|refusal| refusal.key.starts_with("sudo."))
                .and_then(|refusal| refusal.origin.clone());
            check_eq(
                log,
                origin,
                Some(loaded.file("repo/.agents/config.toml")),
                "repo: the warning names the repository's file",
            )?;

            let loaded = load(&Layers {
                repo_user: Some(HOSTILE_TOML),
                ..Layers::default()
            })?;
            check_refused_alone(
                log,
                "repo-user",
                &loaded,
                Scope::RepoUser,
                ConfigScopeTier::Untrusted,
            )?;

            // 2. Against the user's own allowlist: the user's section is the
            //    merged one, and the repository's values are all refused.
            let user = user_toml();
            let loaded = load(&Layers {
                user: Some(&user),
                repo: Some(HOSTILE_TOML),
                repo_user: Some(HOSTILE_TOML),
                ..Layers::default()
            })?;
            log.line(format!(
                "user + repo + repo-user: {}",
                describe(&loaded.resolved)
            ));
            check_eq(
                log,
                merged_section(&loaded.resolved)?,
                user_section(),
                "user + repo + repo-user: the merged [sudo] section is the user's",
            )?;
            check_eq(
                log,
                sudo_refusals(&loaded.resolved),
                every_key_refused_from(&[Scope::Repo, Scope::RepoUser]),
                "user + repo + repo-user: the refused [sudo] values",
            )?;

            // 3. Under the invoking user's own command line, which ranks above
            //    the repository: the command line decides the allowlist, and the
            //    repository still adds nothing (no `allow-dynamic`, no `run-as`).
            let loaded = load(&Layers {
                user: Some(&user),
                repo: Some(HOSTILE_TOML),
                repo_user: Some(HOSTILE_TOML),
                flags: Some(json!({ "sudo": { "allowed-commands": "make install" } })),
                ..Layers::default()
            })?;
            log.line(format!(
                "user + repo + repo-user + command line: {}",
                describe(&loaded.resolved)
            ));
            check_eq(
                log,
                merged_section(&loaded.resolved)?,
                SudoConfig {
                    allowed_commands: Some("make install".to_string()),
                    ..SudoConfig::default()
                },
                "user + repo + repo-user + command line: the merged [sudo] section",
            )?;
            check_eq(
                log,
                sudo_refusals(&loaded.resolved),
                every_key_refused_from(&[Scope::Repo, Scope::RepoUser]),
                "user + repo + repo-user + command line: the refused [sudo] values",
            )?;
            Ok(())
        },
    );
}

/// The layers a task's resolution adds to the host's (`specs/Configuration.md`
/// § "Per-task resolution"): the workspace file, at the enrolled revision and
/// at any other, and the database organization, team, workspace and
/// repository layers. None of them may arm the broker, and none may pin the
/// section over the user's own value.
#[test]
fn sudo_key_scope_a_task_layer_cannot_arm_the_broker() {
    logged("sudo_key_scope_a_task_layer_cannot_arm_the_broker", |log| {
        // 1. The workspace file, enrolled or not.
        for (enrolled, tier) in [
            (true, ConfigScopeTier::Configured),
            (false, ConfigScopeTier::Untrusted),
        ] {
            let loaded = load(&Layers {
                workspace: Some((HOSTILE_TOML, enrolled)),
                ..Layers::default()
            })?;
            let what = format!("workspace-file (enrolled: {enrolled})");
            check_refused_alone(log, &what, &loaded, Scope::WorkspaceFile, tier)?;
        }

        // 2. Each database layer.
        let database = [
            Scope::DbOrg,
            Scope::DbTeam,
            Scope::DbWorkspace,
            Scope::DbRepo,
        ];
        for scope in database {
            let loaded = load(&Layers {
                injected: vec![(scope, hostile_json())],
                ..Layers::default()
            })?;
            check_refused_alone(
                log,
                scope.policy_tag(),
                &loaded,
                scope,
                ConfigScopeTier::Configured,
            )?;
        }

        // 3. Every task layer at once, against the user's own allowlist.
        let user = user_toml();
        let loaded = load(&Layers {
            user: Some(&user),
            workspace: Some((HOSTILE_TOML, true)),
            injected: database.iter().map(|scope| (*scope, hostile_json())).collect(),
            ..Layers::default()
        })?;
        log.line(format!(
            "user + every task layer: {}",
            describe(&loaded.resolved)
        ));
        check_eq(
            log,
            merged_section(&loaded.resolved)?,
            user_section(),
            "user + every task layer: the merged [sudo] section is the user's",
        )?;
        let mut every = database.to_vec();
        every.push(Scope::WorkspaceFile);
        check_eq(
            log,
            sudo_refusals(&loaded.resolved),
            every_key_refused_from(&every),
            "user + every task layer: the refused [sudo] values",
        )?;

        // 4. A database layer below the user's file pinning an allowlist: the
        //    pin would mask the user's own value out of the merge, so it is
        //    refused with the value.
        let loaded = load(&Layers {
            user: Some(&user),
            injected: vec![(
                Scope::DbOrg,
                json!({ "enforced": ["sudo.allowed-commands"], "sudo": { "allowed-commands": "*" } }),
            )],
            ..Layers::default()
        })?;
        log.line(format!(
            "user + pinning db-org: {}",
            describe(&loaded.resolved)
        ));
        check_eq(
            log,
            merged_section(&loaded.resolved)?,
            user_section(),
            "user + pinning db-org: the merged [sudo] section is the user's",
        )?;
        check(
            log,
            loaded.resolved.provenance.refused_pins.contains(&RefusedPin {
                key: "sudo.allowed-commands".to_string(),
                scope: Scope::DbOrg,
                reason: PinRefusal::OutOfScope,
            }),
            "user + pinning db-org: the pin is refused as out of scope",
        )?;
        check(
            log,
            !loaded.resolved.provenance.enforced.contains("sudo.allowed-commands"),
            "user + pinning db-org: no pin on the allowlist is in force",
        )?;
        Ok(())
    });
}

/// The control: the user's own file arms the broker, with nothing refused.
#[test]
fn sudo_key_scope_the_users_own_file_arms_the_broker() {
    logged("sudo_key_scope_the_users_own_file_arms_the_broker", |log| {
        let user = user_toml();
        let loaded = load(&Layers {
            user: Some(&user),
            ..Layers::default()
        })?;
        log.line(format!("user: {}", describe(&loaded.resolved)));
        let section = merged_section(&loaded.resolved)?;
        check_eq(
            log,
            section.clone(),
            user_section(),
            "user: the merged [sudo] section",
        )?;
        check(
            log,
            section.is_armed(),
            "user: the user's allowlist arms the broker",
        )?;
        check_eq(
            log,
            sudo_refusals(&loaded.resolved),
            BTreeSet::new(),
            "user: nothing refused",
        )?;

        let loaded = load(&Layers {
            user: Some("[sudo]\nallow-dynamic = true\n"),
            ..Layers::default()
        })?;
        log.line(format!(
            "user (allow-dynamic): {}",
            describe(&loaded.resolved)
        ));
        check(
            log,
            merged_section(&loaded.resolved)?.is_armed(),
            "user: the user's allow-dynamic arms the broker",
        )?;
        check_eq(
            log,
            sudo_refusals(&loaded.resolved),
            BTreeSet::new(),
            "user (allow-dynamic): nothing refused",
        )?;
        Ok(())
    });
}

/// The control for the layers that keep the section: the system and managed
/// files, the user's file and the invoking user's own input (the environment,
/// `--config` and the command line) keep their documented precedence
/// (`specs/Configuration.md` § "Configuration Layers and Precedence";
/// `specs/Sandboxing/Sudo-Broker.md` § "Configuration"). Each layer, added
/// above the ones before it, decides the allowlist, and nothing is refused.
///
/// The `--config` step is the input a launch loads today. The sudo flags and
/// the `AH_SUDO_<KEY>` variables do not reach the loader (`ah agent start`
/// applies them over the loaded section, `SudoSettings::resolve` in `ah-cli`),
/// so the environment and command-line steps pin the loader's admission of
/// those two layers: a `sudo.*` value either one ever carries keeps its place.
#[test]
fn sudo_key_scope_system_managed_and_process_input_keep_their_precedence() {
    logged(
        "sudo_key_scope_system_managed_and_process_input_keep_their_precedence",
        |log| {
            let section = |allowlist: &str| json!({ "sudo": { "allowed-commands": allowlist } });
            let file = |allowlist: &str| format!("[sudo]\nallowed-commands = \"{allowlist}\"\n");
            let (system, user, cli_config) =
                (file("system *"), file("user *"), file("cli-config *"));
            let mut layers = Layers::default();
            // Lowest first; each step's allowlist is `<step> *`.
            for step in [
                "system",
                "managed",
                "user",
                "environment",
                "cli-config",
                "command-line",
            ] {
                match step {
                    "system" => layers.system = Some(&system),
                    "managed" => layers.injected.push((Scope::Managed, section("managed *"))),
                    "user" => layers.user = Some(&user),
                    "environment" => layers.injected.push((Scope::Env, section("environment *"))),
                    "cli-config" => layers.cli_config = Some(&cli_config),
                    _ => layers.flags = Some(section("command-line *")),
                }
                let loaded = load(&layers)?;
                log.line(format!("up to {step}: {}", describe(&loaded.resolved)));
                let expected = format!("{step} *");
                check_eq(
                    log,
                    merged_section(&loaded.resolved)?.allowed_commands.as_deref(),
                    Some(expected.as_str()),
                    &format!("up to {step}: the allowlist"),
                )?;
                check_eq(
                    log,
                    sudo_refusals(&loaded.resolved),
                    BTreeSet::new(),
                    &format!("up to {step}: nothing refused"),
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
