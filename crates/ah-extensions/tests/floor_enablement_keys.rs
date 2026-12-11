// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The monotonic policy floor over the per-Extension enablement keys
//! (`ah_extensions::floor::clamp_untrusted_enablement_keys`). A lower-trust
//! scope, such as a repository's `.agents/config.toml`, may disable freely. It
//! may enable a privileged Extension only when a trusted scope already permits
//! it, through that scope's own `extensions.<name>.enabled = true` or its
//! `[extensions] default` list. An Extension the classifier does not know
//! counts as privileged (fail-closed). See `specs/Extensions.md`
//! §"Capability-bearing parts and grants" and `specs/Configuration.md`
//! §"Security-critical keys and the monotonic policy floor".
//!
//! The real `config-core` loader resolves the layers from TOML files in a
//! temporary directory, so the floor reads the same winning layer and per-key
//! history that a launch sees. The privilege classification is the injected
//! classifier that the floor takes by design.

mod support;

use std::io::Write;
use std::path::Path;

use ah_extensions::enabled_flags;
use ah_extensions::floor::{
    ExtensionClampDiagnostic, clamp_untrusted_enablement_keys, layered_default_contributions,
};
use config_core::Scope;
use config_core::paths::Paths;
use serde_json::json;
use support::logged;

/// The privilege classifier injected into the floor. `sneaky-cred` and
/// `user-granted` carry credentials (privileged), `repo-skill` is skills-only,
/// and the classifier does not know any other name.
fn privileged(name: &str) -> Option<bool> {
    match name {
        "sneaky-cred" | "user-granted" => Some(true),
        "repo-skill" => Some(false),
        _ => None,
    }
}

/// Resolve a user file (trusted) and a repository file (untrusted) under
/// `dir` through the real layering. Each call overwrites both files, so one
/// directory serves several resolutions.
fn resolve(dir: &Path, user: &str, repo: &str) -> config_core::Resolved {
    let user_path = dir.join("user.toml");
    let repo_path = dir.join("repo").join(".agents").join("config.toml");
    std::fs::create_dir_all(repo_path.parent().expect("the repository file has a parent"))
        .expect("create the repository's .agents directory");
    std::fs::write(&user_path, user).expect("write the user file");
    std::fs::write(&repo_path, repo).expect("write the repository file");
    let paths = Paths {
        system: dir.join("absent-system.toml"),
        user: user_path,
        repo: Some(repo_path),
        repo_user: None,
        cli_config: None,
    };
    let resolved = config_core::load_all(&paths, None).expect("the layers resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "precondition: both layers load: {:?}",
        resolved.layer_errors
    );
    resolved
}

/// Apply the floor to `resolved`'s enablement keys. The `[extensions] default`
/// contributions come from the same resolution, as they do at launch.
fn clamp(resolved: &config_core::Resolved) -> Vec<ExtensionClampDiagnostic> {
    let per_scope = layered_default_contributions(&resolved.provenance);
    clamp_untrusted_enablement_keys(&resolved.json, &per_scope, &resolved.provenance, privileged)
}

/// The clamped Extension names, in the order the floor reported them.
fn clamped_names(clamped: &[ExtensionClampDiagnostic]) -> Vec<&str> {
    clamped.iter().map(|diagnostic| diagnostic.extra.as_str()).collect()
}

/// A repository cannot grant itself a privileged Extension by writing
/// `[extensions.<name>] enabled = true` when no trusted scope enables or lists
/// it. That grant is clamped, and the diagnostic names the key, the repository
/// scope and the Extension. The same file may still enable a skills-only
/// Extension, and it may re-assert a privileged one that the user scope
/// enabled.
///
/// Kills two mutants:
/// - `crates/ah-extensions/src/floor.rs:321:47: replace && with || in
///   clamp_untrusted_enablement_keys`. The repository's own `true` would count
///   as a trusted grant, so nothing would be clamped.
/// - `crates/ah-extensions/src/floor.rs:324:34: delete ! in
///   clamp_untrusted_enablement_keys`. The privileged Extension would pass and
///   the skills-only one would be clamped instead.
#[test]
fn repository_enablement_key_cannot_self_grant_a_privileged_extension() {
    logged("floor-repository-self-grant", |log| {
        let dir = tempfile::tempdir()?;
        let resolved = resolve(
            dir.path(),
            "[extensions.user-granted]\nenabled = true\n",
            "[extensions.sneaky-cred]\nenabled = true\n\
             [extensions.repo-skill]\nenabled = true\n\
             [extensions.user-granted]\nenabled = true\n",
        );
        writeln!(log, "winners: {:?}", resolved.provenance.winner)?;
        assert_eq!(
            resolved.provenance.winner.get("extensions.sneaky-cred.enabled"),
            Some(&Scope::Repo),
            "precondition: the repository's enablement key is the winning one"
        );

        let clamped = clamp(&resolved);
        writeln!(log, "clamped: {clamped:?}")?;
        assert_eq!(
            clamped_names(&clamped),
            ["sneaky-cred"],
            "only the privileged Extension that no trusted scope permits is clamped: {clamped:?}"
        );
        let diagnostic = &clamped[0];
        assert_eq!(
            diagnostic.scope,
            Scope::Repo,
            "the diagnostic names the untrusted scope that wrote the key"
        );
        assert!(
            diagnostic.reason.contains(
                "extensions.sneaky-cred.enabled: repo scope may not enable privileged Extension \
                 'sneaky-cred'"
            ),
            "the diagnostic names the key, the scope and the Extension: {}",
            diagnostic.reason
        );
        Ok(())
    });
}

/// A trusted scope's `[extensions] default` list permits the repository's
/// enablement key for an Extension it lists, even though no trusted layer
/// writes that Extension's key. The list and the keys are two spellings of one
/// grant and obey one floor. Without the list, the same repository key is
/// clamped.
///
/// Kills `crates/ah-extensions/src/floor.rs:316:49: replace || with && in
/// clamp_untrusted_enablement_keys`. Under that mutant, a name that a trusted
/// list permits is judged again because its key's winning layer is
/// untrusted, and it is clamped.
#[test]
fn trusted_default_list_permits_an_untrusted_enablement_key() {
    logged("floor-trusted-default-list", |log| {
        let dir = tempfile::tempdir()?;
        let repo = "[extensions.sneaky-cred]\nenabled = true\n";

        let listed = resolve(
            dir.path(),
            "[extensions]\ndefault = [\"sneaky-cred\"]\n",
            repo,
        );
        let contributions = layered_default_contributions(&listed.provenance);
        writeln!(log, "default contributions: {contributions:?}")?;
        assert_eq!(
            contributions,
            vec![(Scope::User, vec!["sneaky-cred".to_string()])],
            "precondition: the user scope's list is the only `[extensions] default` contribution"
        );
        assert!(
            enabled_flags(&listed.json).contains("sneaky-cred"),
            "precondition: the merged document enables the Extension"
        );
        assert_eq!(
            listed.provenance.winner.get("extensions.sneaky-cred.enabled"),
            Some(&Scope::Repo),
            "precondition: the repository's enablement key is the winning one"
        );
        let clamped = clamp(&listed);
        writeln!(log, "with the trusted list, clamped: {clamped:?}")?;
        assert!(
            clamped.is_empty(),
            "a trusted `[extensions] default` list permits the repository's key: {clamped:?}"
        );

        // Control: with no trusted list, the same repository key is clamped.
        let unlisted = resolve(dir.path(), "", repo);
        let clamped = clamp(&unlisted);
        writeln!(log, "without the trusted list, clamped: {clamped:?}")?;
        assert_eq!(
            clamped_names(&clamped),
            ["sneaky-cred"],
            "without the trusted list, the repository's key is a self-grant: {clamped:?}"
        );
        Ok(())
    });
}

/// A trusted layer's `enabled = false` is not a grant. When a repository flips
/// the user scope's `false` to `true` for a privileged Extension, the grant is
/// clamped.
///
/// Kills two mutants:
/// - `crates/ah-extensions/src/floor.rs:321:47: replace && with || in
///   clamp_untrusted_enablement_keys`. Any `true` in the key's history would
///   count as a trusted grant, including the repository's own.
/// - `crates/ah-extensions/src/floor.rs:324:34: delete ! in
///   clamp_untrusted_enablement_keys`. The privileged Extension would pass.
#[test]
fn trusted_false_does_not_permit_an_untrusted_true() {
    logged("floor-trusted-false", |log| {
        let dir = tempfile::tempdir()?;
        let resolved = resolve(
            dir.path(),
            "[extensions.sneaky-cred]\nenabled = false\n",
            "[extensions.sneaky-cred]\nenabled = true\n",
        );
        let history = resolved.provenance.changes.get("extensions.sneaky-cred.enabled");
        writeln!(log, "history: {history:?}")?;
        assert_eq!(
            history,
            Some(&vec![
                (Scope::User, json!(false)),
                (Scope::Repo, json!(true))
            ]),
            "precondition: the key's history holds the user's `false` under the repository's \
             `true`"
        );

        let clamped = clamp(&resolved);
        writeln!(log, "clamped: {clamped:?}")?;
        assert_eq!(
            clamped_names(&clamped),
            ["sneaky-cred"],
            "a trusted `false` does not permit the repository's `true`: {clamped:?}"
        );
        Ok(())
    });
}

/// An Extension that the classifier does not know (`None`) counts as
/// privileged, fail-closed. When a repository enables it and no trusted scope
/// permits it, the grant is clamped.
///
/// Kills two mutants:
/// - `crates/ah-extensions/src/floor.rs:324:34: delete ! in
///   clamp_untrusted_enablement_keys`. The unknown Extension would be read as
///   privileged and therefore let through.
/// - `crates/ah-extensions/src/floor.rs:321:47: replace && with || in
///   clamp_untrusted_enablement_keys`. The repository's own `true` would count
///   as a grant.
#[test]
fn unknown_extension_enabled_by_the_repository_is_clamped_fail_closed() {
    logged("floor-unknown-extension", |log| {
        let dir = tempfile::tempdir()?;
        // `privileged` answers `None` for `mystery`: the classifier does not know it.
        let resolved = resolve(dir.path(), "", "[extensions.mystery]\nenabled = true\n");

        let clamped = clamp(&resolved);
        writeln!(log, "clamped: {clamped:?}")?;
        assert_eq!(
            clamped_names(&clamped),
            ["mystery"],
            "an unknown Extension that a repository enables is clamped: {clamped:?}"
        );
        assert_eq!(
            clamped[0].scope,
            Scope::Repo,
            "the diagnostic names the repository scope that wrote the key"
        );
        Ok(())
    });
}
