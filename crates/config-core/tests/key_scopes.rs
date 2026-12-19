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
