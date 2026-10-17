// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layered `[extensions]` resolution across config scopes (Extensions M2; the
//! layering itself was first verified as EX3 under the retired `[extras]`
//! spelling).
//!
//! These tests mirror `sandbox_config_precedence.rs`: they write real config
//! files, drive the real `config-core` `load_all` layering, and assert the
//! resolved effective value AND provenance. No mocks are used. They verify that
//! a repo-scope `[extensions] default` is inherited by every workspace including
//! that repo (Repo scope IS the workspace-inheritance mechanism), that it merges
//! with user/system defaults by the documented precedence, that
//! `[extensions.trust]` layers the same way, and that the retired `[extras]`
//! spelling is not read as `[extensions]`.
//!
//! The security dimension (the monotonic policy floor over privileged Extension
//! grants) is verified separately in `crates/ah-cli`
//! (`verify_extra_grant_obeys_monotonic_floor`), because privilege
//! classification requires `ah-extensions`, on which `ah-config-types`
//! deliberately does not depend.

use ah_config_types::extensions::{ExtensionsConfig, UnsignedTrustPolicy};
use config_core::provenance::Scope;
use config_core::{Resolved, load_all, paths::Paths};
use std::fs;
use std::path::{Path, PathBuf};

/// Config files for the System, User and (optionally) Repo scopes of one test,
/// written under a fresh temporary directory that lives as long as the value.
struct Layers {
    _temp: tempfile::TempDir,
    paths: Paths,
}

impl Layers {
    /// Write `system`, `user` and, when given, `repo` (as
    /// `<repo>/.agents/config.toml`) and return the matching [`Paths`].
    fn new(system: &str, user: &str, repo: Option<&str>) -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let system_path = write(temp.path(), "system_config.toml", system);
        let user_path = write(temp.path(), "user_config.toml", user);
        let repo_path = repo.map(|body| write(temp.path(), "repo/.agents/config.toml", body));
        Self {
            paths: Paths {
                system: system_path,
                user: user_path,
                repo: repo_path,
                repo_user: None,
                cli_config: None,
            },
            _temp: temp,
        }
    }

    fn resolve(&self) -> Resolved {
        load_all(&self.paths, None).unwrap()
    }
}

fn write(root: &Path, relative: &str, body: &str) -> PathBuf {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, body).unwrap();
    path
}

fn extensions(resolved: &Resolved) -> ExtensionsConfig {
    config_core::extract::get_at(&resolved.json, "extensions").unwrap()
}

fn strings(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|value| value.to_string()).collect())
}

/// A repo-scope `[extensions] default` is inherited by every workspace
/// including that repo, and merges with user/system defaults by the documented
/// precedence (arrays replace wholesale; the highest-precedence scope that sets
/// the key wins). Asserts the resolved effective set, `provenance.winner`, and
/// the full per-scope history the monotonic floor reads.
#[test]
fn verify_repo_default_extensions_apply_across_workspaces() {
    let layers = Layers::new(
        "[extensions]\ndefault = [\"org-baseline\"]\n",
        "[extensions]\ndefault = [\"figma-wireframing\", \"user-fav\"]\n",
        Some("[extensions]\ndefault = [\"figma-wireframing\", \"spec-review\"]\n"),
    );
    let resolved = layers.resolve();

    assert_eq!(
        extensions(&resolved).default,
        strings(&["figma-wireframing", "spec-review"]),
        "repo-scope [extensions] default should be the inherited effective set"
    );
    assert_eq!(
        resolved.provenance.winner.get("extensions.default"),
        Some(&Scope::Repo),
        "the repo scope should be the winner for extensions.default"
    );

    // The full ordered per-scope contribution history is recorded (System <
    // User < Repo), giving the monotonic-floor resolver the per-scope visibility
    // it needs despite arrays merging wholesale.
    let history = resolved
        .provenance
        .changes
        .get("extensions.default")
        .expect("extensions.default change history should be recorded");
    let scopes: Vec<Scope> = history.iter().map(|(scope, _)| *scope).collect();
    assert_eq!(scopes, vec![Scope::System, Scope::User, Scope::Repo]);
}

/// Without a repo scope, the highest file-based scope that sets the key wins by
/// the documented precedence (user over system).
#[test]
fn verify_user_default_extensions_win_over_system_without_repo() {
    let layers = Layers::new(
        "[extensions]\ndefault = [\"org-baseline\"]\n",
        "[extensions]\ndefault = [\"figma-wireframing\", \"user-fav\"]\n",
        None,
    );
    let resolved = layers.resolve();
    assert_eq!(
        extensions(&resolved).default,
        strings(&["figma-wireframing", "user-fav"]),
        "user-scope [extensions] default should win over system when no repo scope sets it"
    );
    assert_eq!(
        resolved.provenance.winner.get("extensions.default"),
        Some(&Scope::User)
    );
}

/// A scope that does not set the key leaves the lower scope's value standing.
#[test]
fn verify_system_default_extensions_stand_when_no_higher_scope_sets_them() {
    let layers = Layers::new(
        "[extensions]\ndefault = [\"org-baseline\"]\n",
        "# no [extensions] at user scope\n",
        Some("[extensions.trust]\nunsigned = \"warn\"\n"),
    );
    let resolved = layers.resolve();
    assert_eq!(extensions(&resolved).default, strings(&["org-baseline"]));
    assert_eq!(
        resolved.provenance.winner.get("extensions.default"),
        Some(&Scope::System)
    );
}

/// `[extensions.trust]` merges key by key: the repo scope's `unsigned` wins
/// over the user's, while the user's `require-signature`, which the repo does
/// not set, stands. (Whether a lower-trust scope may *relax* these keys is the
/// security floor's decision, verified in `policy_floor`'s unit tests.)
#[test]
fn verify_extensions_trust_layers_key_by_key() {
    let layers = Layers::new(
        "",
        "[extensions.trust]\nunsigned = \"refuse\"\nrequire-signature = true\n",
        Some("[extensions.trust]\nunsigned = \"warn\"\n"),
    );
    let resolved = layers.resolve();
    let trust = extensions(&resolved).trust.expect("[extensions.trust] resolves");
    assert_eq!(trust.unsigned, Some(UnsignedTrustPolicy::Warn));
    assert_eq!(trust.require_signature, Some(true));
    assert_eq!(
        resolved.provenance.winner.get("extensions.trust.unsigned"),
        Some(&Scope::Repo)
    );
    assert_eq!(
        resolved.provenance.winner.get("extensions.trust.require-signature"),
        Some(&Scope::User)
    );
}

/// The retired `[extras]` spelling is not an alias: an `[extras] default` or
/// `[extras.trust]` table contributes nothing to `[extensions]`, at any scope,
/// even when it is the only scope that names a default. It is not silently
/// ignored either: `config-core` reports each layer carrying a retired key as
/// unloaded, naming the key (see `config-core`'s
/// `a_retired_extras_key_is_reported_with_its_replacement`).
#[test]
fn verify_legacy_extras_section_is_not_read_as_extensions() {
    let layers = Layers::new(
        "[extensions]\ndefault = [\"org-baseline\"]\n",
        "[extras]\ndefault = [\"legacy-fav\"]\n[extras.trust]\nunsigned = \"allow\"\n",
        Some("[extras]\ndefault = [\"legacy-repo\"]\n"),
    );
    let resolved = layers.resolve();
    let effective = extensions(&resolved);
    assert_eq!(
        effective.default,
        strings(&["org-baseline"]),
        "[extras] default must not override [extensions] default"
    );
    assert!(
        effective.trust.is_none(),
        "[extras.trust] must not configure [extensions.trust]"
    );
    assert_eq!(
        resolved.provenance.winner.get("extensions.default"),
        Some(&Scope::System)
    );
    let history = &resolved.provenance.changes["extensions.default"];
    assert_eq!(
        history.iter().map(|(scope, _)| *scope).collect::<Vec<_>>(),
        vec![Scope::System],
        "only the [extensions] layer contributes to extensions.default"
    );
    let reported: Vec<(Scope, Vec<String>)> = resolved
        .layer_errors
        .iter()
        .map(|error| {
            (
                error.scope,
                error.faults.iter().map(ToString::to_string).collect(),
            )
        })
        .collect();
    assert_eq!(
        reported.len(),
        2,
        "both legacy layers are reported: {reported:?}"
    );
    assert!(
        reported.iter().any(|(scope, faults)| *scope == Scope::User
            && faults.iter().any(|f| f.contains("extras.trust.unsigned"))
            && faults.iter().any(|f| f.contains("extras.default"))),
        "{reported:?}"
    );
    assert!(
        reported.iter().any(|(scope, faults)| *scope == Scope::Repo
            && faults.iter().any(|f| f.contains("extensions.default"))),
        "{reported:?}"
    );
}
