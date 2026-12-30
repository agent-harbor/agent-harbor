// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CKS-M1: every configuration key declares a scope, and the loader removes a
//! daemon-wide (`host`) key from every layer its scope does not admit before
//! pins and the policy floor (`specs/Configuration.md` § "Key scopes:
//! daemon-wide and task-scoped keys": "The declaration", "Enforcement at
//! load").
//!
//! No mocks. The completeness tests walk the JSON schema `config-core`
//! validates against (`config_core::loader::schema_json`, built from
//! `config_core::SchemaRoot`) and `SecurityCriticalKey::ALL`. The load tests
//! use the production loader (`load_all_with_workspace_file`) over real files
//! in a temporary directory; the workspace file is handed in as the
//! workspace-source resolver hands it (bytes plus the revision they are and
//! the enrollment), and the database layers are injected as the daemon's
//! fragments store injects them.

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ah_config_types::key_scopes::{self, KeyScope};
use ah_config_types::policy_floor::{ConfigScopeTier, SecurityCriticalKey};
use ah_config_types::sandbox_profiles::SandboxProfileCatalog;
use config_core::provenance::PinRefusal;
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope, load_all_with_workspace_file};
use serde_json::{Value as J, json};
use support::logged;

// ---------------------------------------------------------------------------
// The declaration is complete.
// ---------------------------------------------------------------------------

/// Resolve a local `$ref` (`#/definitions/X` or `#/$defs/X`) against `root`.
fn resolve_ref<'a>(root: &'a J, reference: &str) -> Option<&'a J> {
    let pointer = reference.strip_prefix('#')?;
    root.pointer(pointer)
}

/// Every dotted key and section the schema node at `path` describes, into
/// `out`. A table keyed by name (an object schema with `additionalProperties`)
/// is one `*` segment; an array is a leaf, as the loader treats it (arrays
/// merge whole). `$ref`s are followed, and a reference already being expanded
/// on this path is not expanded again (a recursive schema).
fn collect_schema_keys(
    root: &J,
    node: &J,
    path: &str,
    expanding: &mut Vec<String>,
    out: &mut BTreeSet<String>,
) {
    if let Some(reference) = node.get("$ref").and_then(J::as_str) {
        if expanding.iter().any(|seen| seen == reference) {
            return;
        }
        if let Some(target) = resolve_ref(root, reference) {
            expanding.push(reference.to_string());
            collect_schema_keys(root, target, path, expanding, out);
            expanding.pop();
        }
    }
    for combinator in ["anyOf", "oneOf", "allOf"] {
        for branch in node.get(combinator).and_then(J::as_array).into_iter().flatten() {
            collect_schema_keys(root, branch, path, expanding, out);
        }
    }
    let join = |name: &str| {
        if path.is_empty() {
            name.to_string()
        } else {
            format!("{path}.{name}")
        }
    };
    if let Some(properties) = node.get("properties").and_then(J::as_object) {
        for (name, schema) in properties {
            let key = join(name);
            out.insert(key.clone());
            collect_schema_keys(root, schema, &key, expanding, out);
        }
    }
    if let Some(additional) = node.get("additionalProperties").filter(|value| value.is_object()) {
        let key = join("*");
        out.insert(key.clone());
        collect_schema_keys(root, additional, &key, expanding, out);
    }
}

#[test]
fn every_schema_key_has_a_declared_scope() {
    logged("every_schema_key_has_a_declared_scope", |log| {
        let schema = config_core::loader::schema_json();
        let mut keys = BTreeSet::new();
        collect_schema_keys(schema, schema, "", &mut Vec::new(), &mut keys);
        log.line(format!("{} schema keys and sections", keys.len()));
        // Vacuity guard: the walk reached nested keys and named tables.
        for expected in [
            "repository-fetcher.interval",
            "sandbox.mode",
            "data-sources.*",
            "editor",
        ] {
            if !keys.contains(expected) {
                return Err(format!("the schema walk did not reach {expected}"));
            }
        }
        // The check itself names a key no entry declares.
        if key_scopes::declared_entry("no-such-section.key").is_some() {
            return Err("an undeclared key matched an entry".to_string());
        }
        let undeclared: Vec<&String> =
            keys.iter().filter(|key| key_scopes::declared_entry(key).is_none()).collect();
        for key in &undeclared {
            log.line(format!("no scope entry: {key}"));
        }
        if undeclared.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{} schema keys have no scope entry: {undeclared:?}",
                undeclared.len()
            ))
        }
    });
}

#[test]
fn every_security_critical_key_has_a_declared_scope() {
    logged("every_security_critical_key_has_a_declared_scope", |log| {
        let undeclared: Vec<&str> = SecurityCriticalKey::ALL
            .iter()
            .map(|key| key.dotted())
            .filter(|dotted| key_scopes::declared_entry(dotted).is_none())
            .collect();
        for key in &undeclared {
            log.line(format!("no scope entry: {key}"));
        }
        if undeclared.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{} security-critical keys have no scope entry: {undeclared:?}",
                undeclared.len()
            ))
        }
    });
}

// ---------------------------------------------------------------------------
// Enforcement at load.
// ---------------------------------------------------------------------------

const COMMIT_A: &str = "0123456789abcdef0123456789abcdef01234567";
const COMMIT_B: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// The three revisions a workspace file can be loaded at, with the tier the
/// loader must record for each: the enrolled commit, another commit, and
/// working-tree bytes that are no commit's.
fn revisions() -> Vec<(&'static str, LoadedRevision, ConfigScopeTier)> {
    let commit = |rev: &str| LoadedRevision::Commit(SourceRevision::parse(rev).expect("revision"));
    vec![
        (
            "enrolled revision",
            commit(COMMIT_A),
            ConfigScopeTier::Configured,
        ),
        (
            "another commit",
            commit(COMMIT_B),
            ConfigScopeTier::Untrusted,
        ),
        (
            "uncommitted",
            LoadedRevision::Uncommitted,
            ConfigScopeTier::Untrusted,
        ),
    ]
}

/// A workspace-file layer of `contents` at `revision`, in a workspace
/// enrolled at [`COMMIT_A`].
fn workspace_file(dir: &Path, contents: &str, revision: LoadedRevision) -> WorkspaceFileLayer {
    let locator = SourceLocator {
        repository: ".".to_string(),
        path: WORKSPACE_FILE_PATH.to_string(),
    };
    WorkspaceFileLayer {
        locator: locator.clone(),
        origin: dir.join(WORKSPACE_FILE_PATH).display().to_string(),
        contents: contents.to_string(),
        loaded_revision: revision,
        enrolled: Some(EnrolledSource {
            locator,
            revision: SourceRevision::parse(COMMIT_A).expect("revision"),
        }),
    }
}

/// Paths of a system, user and (optionally) repository file in `dir`.
fn paths_with(dir: &Path, user: &str, repo: Option<&str>) -> config_core::paths::Paths {
    let write = |name: &str, text: &str| -> PathBuf {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, text).expect("write layer");
        path
    };
    config_core::paths::Paths {
        system: write("system.toml", ""),
        user: write("user.toml", user),
        repo: repo.map(|text| write("repo/.agents/config.toml", text)),
        repo_user: None,
        cli_config: None,
    }
}

fn value_at<'a>(json: &'a J, dotted: &str) -> Option<&'a J> {
    dotted.split('.').try_fold(json, |node, part| node.get(part))
}

fn describe(resolved: &Resolved) -> String {
    format!(
        "json: {}\nchanges: {:?}\nrefused pins: {:?}",
        resolved.json, resolved.provenance.changes, resolved.provenance.refused_pins
    )
}

#[test]
#[serial_test::parallel(env)]
fn a_workspace_files_daemon_wide_value_is_refused_at_every_revision() {
    logged(
        "a_workspace_files_daemon_wide_value_is_refused_at_every_revision",
        |log| {
            assert_eq!(
                key_scopes::scope_of("repository-fetcher.interval"),
                KeyScope::Host
            );
            let workspace_text = "editor = \"workspace-editor\"\n\
                                  [repository-fetcher]\ninterval = \"1m\"\n";
            for (user, expected) in [
                (
                    "[repository-fetcher]\ninterval = \"7m\"\n",
                    Some(json!("7m")),
                ),
                ("", None),
            ] {
                for (label, revision, tier) in revisions() {
                    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                    let paths = paths_with(dir.path(), user, None);
                    let layer = workspace_file(dir.path(), workspace_text, revision);
                    if layer.trust_tier() != tier {
                        return Err(format!("{label}: the fixture's tier is not {tier:?}"));
                    }
                    let resolved = load_all_with_workspace_file(
                        &paths,
                        None,
                        &[],
                        Some(&layer),
                        FileLayerPolicy::RejectInvalid,
                    )
                    .map_err(|e| format!("{label}: {e:#}"))?;
                    log.line(format!("user {user:?}, {label}:\n{}", describe(&resolved)));
                    let interval = value_at(&resolved.json, "repository-fetcher.interval");
                    if interval != expected.as_ref() {
                        return Err(format!(
                            "{label}, user {user:?}: repository-fetcher.interval resolved to \
                             {interval:?}, expected {expected:?}"
                        ));
                    }
                    if resolved.provenance.changes.get("repository-fetcher.interval").is_some_and(
                        |changes| changes.iter().any(|(scope, _)| *scope == Scope::WorkspaceFile),
                    ) {
                        return Err(format!(
                            "{label}: the workspace file's value is in the key's history"
                        ));
                    }
                    // The file's task keys load.
                    if resolved.json["editor"] != json!("workspace-editor") {
                        return Err(format!("{label}: the workspace file's editor did not load"));
                    }
                    // The refusal is recorded once, naming the key, the
                    // layer and the tier its revision earned.
                    let refusals = &resolved.provenance.scope_refusals;
                    let matches = |refusal: &&config_core::provenance::ScopeRefusal| {
                        refusal.key == "repository-fetcher.interval"
                            && refusal.scope == Scope::WorkspaceFile
                            && refusal.tier == tier
                            && refusal.key_scope == KeyScope::Host
                            && refusal.value == json!("1m")
                    };
                    if refusals.len() != 1 || refusals.iter().filter(matches).count() != 1 {
                        return Err(format!(
                            "{label}: expected one scope refusal of the workspace file's \
                             interval, got {refusals:?}"
                        ));
                    }
                    let expected_label = if tier == ConfigScopeTier::Configured {
                        "workspace-file (enrolled revision)"
                    } else {
                        "workspace-file (not the enrolled revision)"
                    };
                    if refusals[0].layer_label() != expected_label {
                        return Err(format!(
                            "{label}: the refusal names {:?}",
                            refusals[0].layer_label()
                        ));
                    }
                }
            }
            Ok(())
        },
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_database_or_repository_pin_cannot_mask_a_host_key() {
    logged(
        "a_database_or_repository_pin_cannot_mask_a_host_key",
        |log| {
            let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let user = "[repository-fetcher]\nexclude = [\"github.com/user-excluded/*\"]\n\
                    [credentials.account-limits]\nrefresh-enabled = true\n";
            let repo = "enforced = [\"repository-fetcher.exclude\"]\n\
                    [repository-fetcher]\nexclude = [\"github.com/repo/*\"]\n";
            let paths = paths_with(dir.path(), user, Some(repo));
            let injected = [
                // Below the user's file: a pin with no value of its own, which
                // would mask the user's exclusions out of the merge; and a pin on
                // a table holding a task key and a host table.
                InjectedLayer::with_fragment_and_pins(
                    Scope::DbOrg,
                    json!({ "credentials": { "storage": "os-keychain" } }),
                    "org-fragment",
                    [
                        "repository-fetcher.exclude".to_string(),
                        "credentials".to_string(),
                    ],
                ),
                // Above the user's file: a value and a pin.
                InjectedLayer::with_fragment_and_pins(
                    Scope::DbWorkspace,
                    json!({ "repository-fetcher": { "exclude": ["github.com/db/*"] } }),
                    "workspace-fragment",
                    ["repository-fetcher.exclude".to_string()],
                ),
            ];
            let resolved = load_all_with_workspace_file(
                &paths,
                None,
                &injected,
                None,
                FileLayerPolicy::RejectInvalid,
            )
            .map_err(|e| format!("{e:#}"))?;
            log.line(describe(&resolved));

            let exclude = value_at(&resolved.json, "repository-fetcher.exclude");
            if exclude != Some(&json!(["github.com/user-excluded/*"])) {
                return Err(format!(
                    "repository-fetcher.exclude resolved to {exclude:?}, not the user's"
                ));
            }
            // The organization's pin on `[credentials]` binds its task keys and
            // leaves the user's daemon-wide account limits table alone.
            if value_at(&resolved.json, "credentials.storage") != Some(&json!("os-keychain")) {
                return Err("the organization's credentials.storage did not load".to_string());
            }
            let refresh = value_at(&resolved.json, "credentials.account-limits.refresh-enabled");
            if refresh != Some(&json!(true)) {
                return Err(format!(
                    "the organization's [credentials] pin masked the user's \
                 credentials.account-limits.refresh-enabled: {refresh:?}"
                ));
            }
            // Every pin on the daemon-wide key is refused, whatever the layer's
            // tier, and so is the part of the organization's `[credentials]` pin
            // that covers the account limits table.
            let refused: BTreeSet<(String, Scope, String)> = resolved
                .provenance
                .refused_pins
                .iter()
                .map(|pin| (pin.key.clone(), pin.scope, format!("{:?}", pin.reason)))
                .collect();
            let out_of_scope = format!("{:?}", PinRefusal::OutOfScope);
            for (key, scope) in [
                ("repository-fetcher.exclude", Scope::DbOrg),
                ("repository-fetcher.exclude", Scope::DbWorkspace),
                ("repository-fetcher.exclude", Scope::Repo),
                ("credentials.account-limits", Scope::DbOrg),
            ] {
                if !refused.contains(&(key.to_string(), scope, out_of_scope.clone())) {
                    return Err(format!(
                        "no OutOfScope refusal of {scope:?}'s pin on {key}: {refused:?}"
                    ));
                }
            }
            if resolved.provenance.pin_covering("repository-fetcher.exclude").is_some()
                || resolved
                    .provenance
                    .pin_covering("credentials.account-limits.refresh-enabled")
                    .is_some()
            {
                return Err("a refused pin is reported as binding".to_string());
            }
            if resolved.provenance.pin_covering("credentials.storage").map(|(_, s)| s)
                != Some(Scope::DbOrg)
            {
                return Err(
                    "the organization's pin on [credentials] binds its task keys".to_string(),
                );
            }
            // The database workspace layer's and the repository's values are
            // refused by scope too.
            let value_refusals: BTreeSet<(String, Scope)> = resolved
                .provenance
                .scope_refusals
                .iter()
                .map(|refusal| (refusal.key.clone(), refusal.scope))
                .collect();
            for scope in [Scope::DbWorkspace, Scope::Repo] {
                if !value_refusals.contains(&("repository-fetcher.exclude".to_string(), scope)) {
                    return Err(format!(
                        "{scope:?}'s exclude was not refused: {value_refusals:?}"
                    ));
                }
            }
            Ok(())
        },
    );
}

/// `l10n.dir` is an `invocation` key that admits only the host's own files,
/// so neither a workspace file nor a repository file can choose the catalogs
/// Agent Harbor's interface is rendered from, while `locale` loads from every
/// layer (`specs/Localization.md` § "Catalog providers selected at build
/// time", `l10n.dir`).
#[test]
#[serial_test::parallel(env)]
fn l10n_dir_comes_only_from_the_hosts_own_files() {
    logged("l10n_dir_comes_only_from_the_hosts_own_files", |log| {
        let untrusted = "locale = \"de\"\n[l10n]\ndir = \"/untrusted/l10n\"\n";
        for (user, expected) in [
            (
                "[l10n]\ndir = \"/home/me/l10n\"\n",
                Some(json!("/home/me/l10n")),
            ),
            ("", None),
        ] {
            for (label, revision, _tier) in revisions() {
                let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
                let paths = paths_with(dir.path(), user, Some(untrusted));
                let layer = workspace_file(dir.path(), untrusted, revision);
                let resolved = load_all_with_workspace_file(
                    &paths,
                    None,
                    &[],
                    Some(&layer),
                    FileLayerPolicy::RejectInvalid,
                )
                .map_err(|e| format!("{label}: {e:#}"))?;
                log.line(format!("user {user:?}, {label}:\n{}", describe(&resolved)));
                let got = value_at(&resolved.json, "l10n.dir");
                if got != expected.as_ref() {
                    return Err(format!(
                        "{label}, user {user:?}: l10n.dir resolved to {got:?}, expected {expected:?}"
                    ));
                }
                // Vacuity guard: the same files' `locale` does load (it is in
                // the key's history from both layers), so the layers were read
                // and only `l10n.dir` was refused. The final value may come
                // from AH_LOCALE, which the test runner pins.
                let locale_from = |scope: Scope| {
                    resolved.provenance.changes.get("locale").is_some_and(|changes| {
                        changes.iter().any(|(from, value)| *from == scope && *value == json!("de"))
                    })
                };
                if !locale_from(Scope::WorkspaceFile) || !locale_from(Scope::Repo) {
                    return Err(format!(
                        "{label}: the untrusted layers' locale did not load"
                    ));
                }
                if value_at(&resolved.json, "l10n")
                    .is_some_and(|l| l.get("dir") == Some(&json!("/untrusted/l10n")))
                {
                    return Err(format!(
                        "{label}: an untrusted l10n.dir reached the resolved config"
                    ));
                }
                let refused: Vec<_> = resolved
                    .provenance
                    .scope_refusals
                    .iter()
                    .filter(|r| r.key == "l10n.dir")
                    .collect();
                if refused.len() != 2 {
                    return Err(format!(
                        "{label}: expected the workspace and repository l10n.dir refused, got {refused:?}"
                    ));
                }
            }
        }
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// `[sudo]` and `[sandbox.sudo]`: no workspace or repository layer
// (`specs/Configuration.md` § "`[sudo]` Section").
// ---------------------------------------------------------------------------

/// The user's settings.
const USERS_SUDO: &str = "[sudo]\nallowed-commands = \"users\"\nkeepalive-secs = 30\n\
                          [sandbox.sudo]\nrun-as = \"users-account\"\n";
/// The settings of the layer under test, in both tables. The two other keys
/// show that the rest of its document loads.
const LAYERS_SUDO: &str = "editor = \"layers-editor\"\n\
                           [sudo]\nallowed-commands = \"made-up-command\"\nallow-dynamic = true\n\
                           [sandbox]\ncontainers = false\n\
                           [sandbox.sudo]\nrun-as = \"made-up-account\"\n";
/// The same document without a value for `sudo`.
const NO_SUDO: &str = "editor = \"layers-editor\"\n[sandbox]\ncontainers = false\n";
/// Every way to pin them: the tables, a table that holds one, single keys.
const SUDO_PINS: &[&str] = &[
    "sudo",
    "sudo.allowed-commands",
    "sudo.run-as",
    "sandbox",
    "sandbox.sudo",
    "sandbox.sudo.run-as",
];

/// Load `user` as the user's file, `flags` as the command line, and `document`
/// as the layer at `scope`. A workspace file is loaded at `revision`, in a
/// workspace that is enrolled at [`COMMIT_A`] or not at all.
fn load_sudo(
    user: &str,
    document: &str,
    scope: Scope,
    (revision, enrolled): (LoadedRevision, bool),
    flags: Option<&J>,
) -> Result<Resolved, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut paths = paths_with(dir.path(), user, None);
    let mut injected = Vec::new();
    let mut workspace = None;
    let file = |name: &str| -> Result<PathBuf, String> {
        let path = dir.path().join(name);
        std::fs::write(&path, document).map_err(|e| e.to_string())?;
        Ok(path)
    };
    match scope {
        Scope::System => paths.system = file("system.toml")?,
        Scope::User => paths.user = file("user.toml")?,
        Scope::Repo => paths.repo = Some(file("config.toml")?),
        Scope::RepoUser => paths.repo_user = Some(file("config.user.toml")?),
        Scope::CliConfig => paths.cli_config = Some(file("given.toml")?),
        Scope::Managed => {
            let path = config_core::paths::managed_config_path(&paths.system)
                .filter(|path| path.starts_with(dir.path()))
                .ok_or("no managed file in the test's directory")?;
            std::fs::create_dir_all(path.parent().expect("parent")).map_err(|e| e.to_string())?;
            std::fs::write(path, document).map_err(|e| e.to_string())?;
        }
        Scope::WorkspaceFile => {
            let mut layer = workspace_file(dir.path(), document, revision);
            if !enrolled {
                layer.enrolled = None;
            }
            workspace = Some(layer);
        }
        Scope::DbOrg | Scope::DbTeam | Scope::DbWorkspace | Scope::DbRepo => {
            let document: J = toml::from_str(document).map_err(|e| e.to_string())?;
            injected.push(InjectedLayer::with_fragment(scope, document, "fragment"));
        }
        Scope::BuiltIn | Scope::Env | Scope::Flags => {
            return Err(format!("{scope:?} is not loaded from a document here"));
        }
    }
    load_all_with_workspace_file(
        &paths,
        flags,
        &injected,
        workspace.as_ref(),
        FileLayerPolicy::RejectInvalid,
    )
    .map_err(|e| format!("{e:#}"))
}

/// `document` with `pins`.
fn pinned(document: &str, pins: &[&str]) -> String {
    format!("enforced = {pins:?}\n{document}")
}

/// What is wrong with a load in which the layer at `scope` may neither set nor
/// pin the keys.
fn sudo_refusal_faults(
    resolved: &Resolved,
    scope: Scope,
    user: &str,
    document: &str,
) -> Vec<String> {
    let mut faults = Vec::new();
    let users = |value: J| (!user.is_empty()).then_some(value);
    for (key, expected) in [
        ("sudo.allowed-commands", users(json!("users"))),
        ("sudo.keepalive-secs", users(json!(30))),
        ("sudo.allow-dynamic", None),
        // The command line is above every other layer, so a pin that held
        // would keep this one back.
        ("sudo.run-as", Some(json!("flags-account"))),
        ("sandbox.sudo.run-as", users(json!("users-account"))),
        // The rest of the document loads.
        ("sandbox.containers", Some(json!(false))),
    ] {
        let found = value_at(&resolved.json, key);
        if found != expected.as_ref() {
            faults.push(format!("{key} is {found:?}, expected {expected:?}"));
        }
    }
    let provenance = &resolved.provenance;
    let refused: Vec<&str> =
        provenance.scope_refusals.iter().map(|refusal| refusal.key.as_str()).collect();
    let expected: &[&str] = if document.contains("made-up-account") {
        &[
            "sandbox.sudo.run-as",
            "sudo.allow-dynamic",
            "sudo.allowed-commands",
        ]
    } else {
        &[]
    };
    if refused != expected {
        faults.push(format!("refused {refused:?}, expected {expected:?}"));
    }
    for refusal in &provenance.scope_refusals {
        let reason = refusal.reason();
        if refusal.scope != scope
            || !refusal.layer_label().starts_with(scope.policy_tag())
            || !reason.contains("workspace or repository")
            || reason.contains("made-up")
        {
            faults.push(format!("the refusal says {refusal:?}, {reason:?}"));
        }
    }
    for pin in SUDO_PINS.iter().filter(|pin| pin.contains("sudo")) {
        let refused = provenance.refused_pins.iter().any(|refused| {
            refused.key == *pin
                && refused.scope == scope
                && refused.reason == PinRefusal::OutOfScope
        });
        if refused != document.contains("enforced") {
            faults.push(format!("the pin on {pin} is refused: {refused}"));
        }
        if let Some(binding) = provenance.pin_covering(pin) {
            faults.push(format!("{pin} is reported as pinned: {binding:?}"));
        }
    }
    faults
}

/// The layer at `scope`, loaded at each of `revisions`, neither sets nor pins
/// the keys: with a value, with a pin and with both, beside a user's file with
/// and without a value of its own.
fn sudo_is_refused_from(
    test: &str,
    scope: Scope,
    revisions: Vec<(&'static str, LoadedRevision, bool)>,
) {
    logged(test, |log| {
        let flags = json!({ "sudo": { "run-as": "flags-account" } });
        let mut faults = Vec::new();
        for (revision, loaded, enrolled) in revisions {
            for (kind, document) in [
                ("a value", LAYERS_SUDO.to_string()),
                ("a pin", pinned(NO_SUDO, SUDO_PINS)),
                ("a value and a pin", pinned(LAYERS_SUDO, SUDO_PINS)),
            ] {
                for user in [USERS_SUDO, ""] {
                    let label = format!("{revision}, {kind}, user {user:?}");
                    let source = (loaded.clone(), enrolled);
                    let resolved = load_sudo(user, &document, scope, source, Some(&flags))
                        .map_err(|e| format!("{label}: {e}"))?;
                    log.line(format!("{label}:\n{}", describe(&resolved)));
                    // Vacuity guard: the layer was read.
                    let read =
                        resolved.provenance.changes.get("editor").is_some_and(|changes| {
                            changes.contains(&(scope, json!("layers-editor")))
                        });
                    if !read {
                        return Err(format!("{label}: the layer did not load"));
                    }
                    let found = sudo_refusal_faults(&resolved, scope, user, &document);
                    faults.extend(found.into_iter().map(|fault| format!("{label}: {fault}")));
                }
            }
        }
        if faults.is_empty() {
            Ok(())
        } else {
            Err(faults.join("\n"))
        }
    });
}

/// The layer at `scope` sets the keys, and its pin holds a higher layer's
/// value back.
fn sudo_counts_from(test: &str, scope: Scope) {
    logged(test, |log| {
        for (document, flags, account) in [
            (LAYERS_SUDO.to_string(), None, "made-up-account"),
            (
                pinned(LAYERS_SUDO, &["sudo", "sandbox.sudo"]),
                Some(json!({
                    "sudo": { "allowed-commands": "flags" },
                    "sandbox": { "sudo": { "run-as": "flags-account" } },
                })),
                "made-up-account",
            ),
            (
                LAYERS_SUDO.to_string(),
                Some(json!({ "sandbox": { "sudo": { "run-as": "flags-account" } } })),
                "flags-account",
            ),
        ] {
            let resolved = load_sudo("", &document, scope, no_revision(), flags.as_ref())?;
            log.line(describe(&resolved));
            for (key, expected) in [
                ("sudo.allowed-commands", json!("made-up-command")),
                ("sudo.allow-dynamic", json!(true)),
                ("sandbox.sudo.run-as", json!(account)),
            ] {
                let found = value_at(&resolved.json, key);
                if found != Some(&expected) {
                    return Err(format!("{key} is {found:?}, expected {expected}"));
                }
            }
            let provenance = &resolved.provenance;
            if !provenance.scope_refusals.is_empty() || !provenance.refused_pins.is_empty() {
                return Err("a value or a pin of a trusted layer was refused".to_string());
            }
        }
        Ok(())
    });
}

/// For a layer that is no workspace file.
fn no_revision() -> (LoadedRevision, bool) {
    (LoadedRevision::Uncommitted, false)
}

/// A sandbox profile holds no `sudo`, in any layer: a file with one does not
/// load, and a database layer's profile with one does not resolve.
#[test]
#[serial_test::serial(env)]
fn a_sandbox_profile_holds_no_sudo() {
    std::env::remove_var(config_core::paths::MANAGED_CONFIG_ENV);
    let without = "[sandbox-profiles.x]\nkind = \"local\"\n";
    let with =
        format!("{without}[sandbox-profiles.x.sudo]\nallowed-commands = \"made-up-command\"\n");
    for scope in [
        Scope::System,
        Scope::Managed,
        Scope::User,
        Scope::Repo,
        Scope::RepoUser,
        Scope::CliConfig,
        Scope::WorkspaceFile,
        Scope::DbOrg,
        Scope::DbTeam,
        Scope::DbWorkspace,
        Scope::DbRepo,
    ] {
        for (document, holds) in [(without, true), (with.as_str(), false)] {
            let loaded = load_sudo("", document, scope, no_revision(), None);
            assert_eq!(loaded.is_ok(), holds || scope.is_database(), "{scope:?}");
            let resolved = loaded.and_then(|loaded| {
                SandboxProfileCatalog::from_config(&loaded.sandbox_effective_config())
                    .normalize("x")
                    .map_err(|error| format!("{error:?}"))
            });
            assert_eq!(resolved.is_ok(), holds, "{scope:?}: {resolved:?}");
            if let Err(error) = resolved {
                assert!(error.contains("sudo"), "{scope:?}: {error}");
            }
        }
    }
}

/// An empty table, a name that holds a dot and a table in place of a value are
/// ignored and reported, and leave nothing of `sudo` behind.
#[test]
#[serial_test::parallel(env)]
fn a_sudo_table_of_any_shape_is_ignored_whole() {
    logged("a_sudo_table_of_any_shape_is_ignored_whole", |log| {
        let mut faults = Vec::new();
        for scope in [
            Scope::WorkspaceFile,
            Scope::Repo,
            Scope::RepoUser,
            Scope::DbWorkspace,
            Scope::DbRepo,
        ] {
            let mut cases = vec![
                ("[sudo]\n[sandbox.sudo]\n", ["sandbox.sudo", "sudo"]),
                (
                    "[sudo]\n\"a.b\" = 1\n[sandbox.sudo]\n\"a.b\" = 1\n",
                    ["sandbox.sudo.a.b", "sudo.a.b"],
                ),
            ];
            // A file with this one fails its schema and does not load.
            if scope.is_database() {
                cases.push((
                    "[sudo.allowed-commands]\n[sandbox.sudo.run-as]\n",
                    ["sandbox.sudo.run-as", "sudo.allowed-commands"],
                ));
            }
            for (document, ignored) in cases {
                for user in [USERS_SUDO, ""] {
                    let label = format!("{scope:?}, {document:?}, user {user:?}");
                    let commit = SourceRevision::parse(COMMIT_A).expect("revision");
                    let source = (LoadedRevision::Commit(commit), true);
                    let resolved = load_sudo(user, document, scope, source, None)
                        .map_err(|e| format!("{label}: {e}"))?;
                    log.line(format!("{label}:\n{}", describe(&resolved)));
                    let users: J = toml::from_str(user).map_err(|e| e.to_string())?;
                    for key in ["sudo", "sandbox.sudo"] {
                        let found = value_at(&resolved.json, key);
                        if found != value_at(&users, key) {
                            faults.push(format!("{label}: {key} is {found:?}"));
                        }
                    }
                    let refusals = &resolved.provenance.scope_refusals;
                    let keys: Vec<&str> = refusals.iter().map(|r| r.key.as_str()).collect();
                    if keys != ignored || refusals.iter().any(|r| r.scope != scope) {
                        faults.push(format!("{label}: refused {refusals:?}"));
                    }
                }
            }
        }
        if faults.is_empty() {
            Ok(())
        } else {
            Err(faults.join("\n"))
        }
    });
}

#[test]
#[serial_test::parallel(env)]
fn a_workspace_file_neither_sets_nor_pins_sudo() {
    let commit = |rev| LoadedRevision::Commit(SourceRevision::parse(rev).expect("revision"));
    sudo_is_refused_from(
        "a_workspace_file_neither_sets_nor_pins_sudo",
        Scope::WorkspaceFile,
        vec![
            ("never enrolled", commit(COMMIT_A), false),
            ("another revision", commit(COMMIT_B), true),
            ("uncommitted", LoadedRevision::Uncommitted, true),
            ("the enrolled revision", commit(COMMIT_A), true),
        ],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_repository_file_neither_sets_nor_pins_sudo() {
    let (revision, enrolled) = no_revision();
    sudo_is_refused_from(
        "a_repository_file_neither_sets_nor_pins_sudo",
        Scope::Repo,
        vec![("the file", revision, enrolled)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_repo_user_file_neither_sets_nor_pins_sudo() {
    let (revision, enrolled) = no_revision();
    sudo_is_refused_from(
        "a_repo_user_file_neither_sets_nor_pins_sudo",
        Scope::RepoUser,
        vec![("the file", revision, enrolled)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_workspace_database_layer_neither_sets_nor_pins_sudo() {
    let (revision, enrolled) = no_revision();
    sudo_is_refused_from(
        "a_workspace_database_layer_neither_sets_nor_pins_sudo",
        Scope::DbWorkspace,
        vec![("the fragment", revision, enrolled)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_repository_database_layer_neither_sets_nor_pins_sudo() {
    let (revision, enrolled) = no_revision();
    sudo_is_refused_from(
        "a_repository_database_layer_neither_sets_nor_pins_sudo",
        Scope::DbRepo,
        vec![("the fragment", revision, enrolled)],
    );
}

#[test]
#[serial_test::parallel(env)]
fn an_organization_database_layer_sets_and_pins_sudo() {
    sudo_counts_from(
        "an_organization_database_layer_sets_and_pins_sudo",
        Scope::DbOrg,
    );
}

#[test]
#[serial_test::parallel(env)]
fn a_team_database_layer_sets_and_pins_sudo() {
    sudo_counts_from("a_team_database_layer_sets_and_pins_sudo", Scope::DbTeam);
}

#[test]
#[serial_test::parallel(env)]
fn the_system_file_sets_and_pins_sudo() {
    sudo_counts_from("the_system_file_sets_and_pins_sudo", Scope::System);
}

/// The managed file is found beside the test's system file when no variable
/// names another one, as the test runner's does.
#[test]
#[serial_test::serial(env)]
fn the_managed_file_sets_and_pins_sudo() {
    std::env::remove_var(config_core::paths::MANAGED_CONFIG_ENV);
    sudo_counts_from("the_managed_file_sets_and_pins_sudo", Scope::Managed);
}

#[test]
#[serial_test::parallel(env)]
fn the_user_file_sets_and_pins_sudo() {
    sudo_counts_from("the_user_file_sets_and_pins_sudo", Scope::User);
}

#[test]
#[serial_test::parallel(env)]
fn a_file_given_with_config_sets_and_pins_sudo() {
    sudo_counts_from(
        "a_file_given_with_config_sets_and_pins_sudo",
        Scope::CliConfig,
    );
}
