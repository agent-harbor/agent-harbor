// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[active-proxy]` is read only from the host's own layers: the built-in
//! defaults and the system, managed and user files. A repository file, a
//! repository-user file, a workspace file and the database layers may not set
//! it; the loader reports each refused value (`specs/Configuration.md`
//! § Key scopes, `specs/Active-Proxy.md` § "Asynchronous question rewrite").
//!
//! The control: the same table in the user file still takes effect.
//!
//! No mocks: real files and injected database layers through the production
//! loader.

mod support;

use std::path::Path;

use config_core::paths::Paths;
use config_core::workspace_file::{
    LoadedRevision, SourceLocator, WORKSPACE_FILE_PATH, WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope, load_all_with_workspace_file};
use serde_json::json;
use support::{TestLog, logged};

const TABLE: &str =
    "[active-proxy.rewrite-sync-questions]\nenabled = true\ntarget-cmd = \"some-command\"\n";

/// The layers' contents; each `None` is an empty file or no layer.
#[derive(Default)]
struct Layers<'a> {
    user: &'a str,
    repo: &'a str,
    repo_user: &'a str,
    workspace: Option<&'a str>,
    injected: Vec<InjectedLayer>,
}

fn write(dir: &Path, name: &str, contents: &str) -> Result<std::path::PathBuf, String> {
    let path = dir.join(name);
    std::fs::write(&path, contents).map_err(|error| error.to_string())?;
    Ok(path)
}

fn resolve(dir: &Path, layers: &Layers<'_>) -> Result<Resolved, String> {
    let paths = Paths {
        system: dir.join("absent-system.toml"),
        user: write(dir, "user.toml", layers.user)?,
        repo: Some(write(dir, "repo.toml", layers.repo)?),
        repo_user: Some(write(dir, "repo-user.toml", layers.repo_user)?),
        cli_config: None,
    };
    let workspace = layers.workspace.map(|contents| WorkspaceFileLayer {
        locator: SourceLocator {
            repository: ".".to_string(),
            path: WORKSPACE_FILE_PATH.to_string(),
        },
        origin: dir.join(WORKSPACE_FILE_PATH).display().to_string(),
        contents: contents.to_string(),
        loaded_revision: LoadedRevision::Uncommitted,
        enrolled: None,
    });
    load_all_with_workspace_file(
        &paths,
        None,
        &layers.injected,
        workspace.as_ref(),
        FileLayerPolicy::IgnoreInvalid,
    )
    .map_err(|error| format!("{error:#}"))
}

/// `[active-proxy]` took no value, and a refusal names it.
fn refused(log: &TestLog, what: &str, resolved: &Resolved) -> Result<(), String> {
    log.line(format!(
        "{what}: {:?} refusals {:?}",
        resolved.json.get("active-proxy"),
        resolved.provenance.scope_refusals
    ));
    ensure_eq!(
        log,
        resolved.json.get("active-proxy").cloned(),
        None,
        "from {what}: no value is taken"
    );
    let named = resolved
        .provenance
        .scope_refusals
        .iter()
        .any(|r| r.key.starts_with("active-proxy"));
    ensure_eq!(log, named, true, "from {what}: the refusal is reported");
    Ok(())
}

/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys
#[test]
fn repository_workspace_and_database_layers_cannot_set_active_proxy() {
    logged(
        "repository_workspace_and_database_layers_cannot_set_active_proxy",
        |log| {
            let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
            refused(
                log,
                "the repository file",
                &resolve(
                    dir.path(),
                    &Layers {
                        repo: TABLE,
                        ..Layers::default()
                    },
                )?,
            )?;
            refused(
                log,
                "the repository-user file",
                &resolve(
                    dir.path(),
                    &Layers {
                        repo_user: TABLE,
                        ..Layers::default()
                    },
                )?,
            )?;
            refused(
                log,
                "the workspace file",
                &resolve(
                    dir.path(),
                    &Layers {
                        workspace: Some(TABLE),
                        ..Layers::default()
                    },
                )?,
            )?;
            for scope in [
                Scope::DbOrg,
                Scope::DbTeam,
                Scope::DbWorkspace,
                Scope::DbRepo,
            ] {
                let fragment = json!({ "active-proxy": { "rewrite-sync-questions": { "enabled": true, "target-cmd": "some-command" } } });
                let layers = Layers {
                    injected: vec![InjectedLayer::with_fragment(scope, fragment, "test")],
                    ..Layers::default()
                };
                refused(log, &format!("{scope:?}"), &resolve(dir.path(), &layers)?)?;
            }
            Ok(())
        },
    );
}

/// @tag config-core
/// @tag unit
/// @spec specs/Configuration.md#key-scopes-daemon-wide-and-task-scoped-keys
#[test]
fn the_user_file_still_sets_active_proxy() {
    logged("the_user_file_still_sets_active_proxy", |log| {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let resolved = resolve(
            dir.path(),
            &Layers {
                user: TABLE,
                ..Layers::default()
            },
        )?;
        let target = resolved
            .json
            .pointer("/active-proxy/rewrite-sync-questions/target-cmd")
            .cloned();
        log.line(format!("the user file: {target:?}"));
        ensure_eq!(
            log,
            target,
            Some(json!("some-command")),
            "the user file's value takes effect"
        );
        Ok(())
    });
}
