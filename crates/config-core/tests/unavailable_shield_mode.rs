// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A resolved configuration in which any layer asks for `strict` is refused,
//! whichever value wins (`specs/Outbound-Secret-Shielding.md` § "Launches that
//! are refused").

use config_core::paths::Paths;
use config_core::shield_refusal::{mode_of_variable, place_of, refusal};
use config_core::{
    FileLayerPolicy, InjectedLayer, Scope, load_all_with_injected, load_all_with_workspace_file,
};
use serde_json::json;
use std::path::PathBuf;

/// Paths that resolve to no file.
fn no_files() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

fn layer(scope: Scope, mode: &str) -> InjectedLayer {
    InjectedLayer::new(scope, json!({ "secret-shielding": { "mode": mode } }))
}

fn refused(layers: &[InjectedLayer]) -> Option<(Scope, String)> {
    let resolved = load_all_with_injected(&no_files(), None, layers).expect("resolves");
    refusal(&resolved.provenance, &resolved.layer_errors, &|scope| {
        place_of(scope).to_string()
    })
}

/// Each layer by name, alone and with `off` in every other layer.
#[test]
fn strict_in_any_layer_is_refused_whatever_the_others_say() {
    let scopes = [
        Scope::System,
        Scope::Managed,
        Scope::DbOrg,
        Scope::DbTeam,
        Scope::User,
        Scope::DbWorkspace,
        Scope::Repo,
        Scope::DbRepo,
        Scope::RepoUser,
    ];
    for asks in scopes {
        for lower in ["off", "on"] {
            let layers: Vec<_> = scopes
                .into_iter()
                .map(|scope| layer(scope, if scope == asks { "strict" } else { lower }))
                .collect();
            for layers in [&layers[..], &[layer(asks, "strict")]] {
                let (scope, text) = refused(layers).unwrap_or_else(|| panic!("{asks:?}"));
                assert_eq!(scope, asks);
                assert!(text.contains(place_of(asks)), "{asks:?}: {text}");
                assert!(text.contains("`strict` is not available"), "{text}");
            }
        }
        // The control: no layer asks for it.
        assert_eq!(refused(&[layer(asks, "on")]), None, "{asks:?}");
        assert_eq!(refused(&[layer(asks, "off")]), None, "{asks:?}");
    }
    assert_eq!(refused(&[]), None);
}

/// The workspace file, which is no injected layer.
#[test]
fn strict_in_the_workspace_file_is_refused() {
    use config_core::workspace_file::{LoadedRevision, SourceLocator, WorkspaceFileLayer};
    let resolve = |mode: &str| {
        let file = WorkspaceFileLayer {
            locator: SourceLocator {
                repository: ".".to_string(),
                path: "workspace.toml".to_string(),
            },
            origin: "the workspace file of the test".to_string(),
            contents: format!("[secret-shielding]\nmode = \"{mode}\"\n"),
            loaded_revision: LoadedRevision::Uncommitted,
            enrolled: None,
        };
        let ignoring = FileLayerPolicy::IgnoreInvalid;
        let lower = [layer(Scope::User, "off")];
        let resolved =
            load_all_with_workspace_file(&no_files(), None, &lower, Some(&file), ignoring);
        let resolved = resolved.expect("resolves");
        assert!(
            resolved.layer_errors.is_empty(),
            "the premise: a valid file"
        );
        refusal(&resolved.provenance, &resolved.layer_errors, &|scope| {
            place_of(scope).to_string()
        })
    };
    let (scope, _) = resolve("strict").expect("the workspace file asks for it");
    assert_eq!(scope, Scope::WorkspaceFile);
    assert_eq!(resolve("on"), None);
}

/// A pin of the administrator masks the value, and does not hide that somebody
/// asked for it.
#[test]
fn strict_below_a_pin_is_refused() {
    let pinned = |mode| {
        InjectedLayer::new(
            Scope::Managed,
            json!({
                "secret-shielding": { "mode": mode },
                "enforced": ["secret-shielding.mode"],
            }),
        )
    };
    let layers = [pinned("off"), layer(Scope::User, "strict")];
    let (scope, _) = refused(&layers).expect("hidden by the pin");
    assert_eq!(scope, Scope::User);
    assert_eq!(refused(&[pinned("off"), layer(Scope::User, "on")]), None);
}

/// A file that names the shield and cannot be used is refused; one that says
/// nothing of it is not.
#[test]
fn a_file_that_cannot_be_used_is_refused_when_it_names_the_shield() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut paths = no_files();
    paths.user = dir.path().join("config.toml");
    let resolve = |text: &str| {
        std::fs::write(&paths.user, text).expect("write");
        let ignoring = FileLayerPolicy::IgnoreInvalid;
        let resolved = load_all_with_workspace_file(&paths, None, &[], None, ignoring);
        let resolved = resolved.expect("resolves");
        refusal(&resolved.provenance, &resolved.layer_errors, &|scope| {
            place_of(scope).to_string()
        })
    };
    let (scope, text) =
        resolve("[secret-shielding]\nmode = \"on\"\n[unclosed\n").expect("the file names it");
    assert_eq!(scope, Scope::User);
    assert!(text.contains("cannot be used"), "{text}");
    assert_eq!(resolve("ui = \"tui\"\n[unclosed\n"), None);
    assert_eq!(resolve("[secret-shielding]\nmode = \"on\"\n"), None);
}

/// A user's file that cannot be looked at is refused; an unreadable system file
/// is not, as for every other key.
#[test]
fn a_file_that_cannot_be_read_is_refused_unless_it_is_the_systems() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("file");
    std::fs::write(&file, "").expect("write");
    // Nothing can stand below a file, whoever asks.
    let unreadable = file.join("config.toml");
    let resolve = |paths: &Paths| {
        let ignoring = FileLayerPolicy::IgnoreInvalid;
        let resolved = load_all_with_workspace_file(paths, None, &[], None, ignoring);
        let resolved = resolved.expect("resolves");
        assert_eq!(resolved.layer_errors.len(), 1, "the premise: one layer");
        refusal(&resolved.provenance, &resolved.layer_errors, &|scope| {
            place_of(scope).to_string()
        })
    };
    let user = Paths {
        user: unreadable.clone(),
        ..no_files()
    };
    let (scope, _) = resolve(&user).expect("the user's file is refused");
    assert_eq!(scope, Scope::User);
    let system = Paths {
        system: unreadable,
        ..no_files()
    };
    assert_eq!(resolve(&system), None, "the system's file");
}

/// The variable: unset, empty and `off` ask for nothing; a word that is no mode
/// is an error that does not repeat it.
#[test]
fn the_variable_is_read_or_refused() {
    use ah_config_types::secret_shielding::SecretShieldMode;
    let read = |text: &str| mode_of_variable(Some(text.as_ref()));
    assert_eq!(mode_of_variable(None), Ok(SecretShieldMode::Off));
    assert_eq!(read(" "), Ok(SecretShieldMode::Off));
    assert_eq!(read("off"), Ok(SecretShieldMode::Off));
    assert_eq!(read(" ON "), Ok(SecretShieldMode::On));
    assert_eq!(read("Strict"), Ok(SecretShieldMode::Strict));
    let error = read("strcit").expect_err("no mode").to_string();
    assert!(!error.contains("strcit"), "{error}");
}
