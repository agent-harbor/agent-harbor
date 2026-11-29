// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[workspace-tools]` loads through the real configuration layers and
//! resolves its defaults, with `tui-user-shell` as the deprecated alias of
//! `workspace-tools.terminal` (`specs/Configuration.md` § `[workspace-tools]`
//! Section; milestone M2 of
//! `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`).
//!
//! No mocks: real TOML files through the real loader (`load_all`), then the
//! resolution the session TUI uses.

use ah_config_types::workspace_tools::{
    WorkspaceTool, WorkspaceToolPlacement, WorkspaceTools, WorkspaceToolsKeys,
};
use config_core::{LayerFault, Scope, extract, load_all, loader::parse_layer, paths::Paths};

/// The login shell the resolution is given: a value no default or file in
/// these cases spells, so a terminal equal to it came from the default.
const LOGIN_SHELL: &str = "/test/login-shell";

/// A system file and a user file; `system` and `user` are their contents
/// (`None`: the file does not exist).
fn layered(dir: &std::path::Path, system: Option<&str>, user: Option<&str>) -> Paths {
    let write = |name: &str, text: Option<&str>| {
        let path = dir.join(name);
        if let Some(text) = text {
            std::fs::write(&path, text).expect("write a configuration file");
        }
        path
    };
    Paths {
        system: write("system.toml", system),
        user: write("user.toml", user),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// Load the layers and resolve `[workspace-tools]`; every layer must load.
fn resolve(system: Option<&str>, user: Option<&str>) -> WorkspaceTools {
    let tmp = tempfile::tempdir().expect("tempdir");
    let resolved = load_all(&layered(tmp.path(), system, user), None).expect("resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "every layer loads: {:?}",
        resolved.layer_errors
    );
    extract::get::<WorkspaceToolsKeys>(&resolved.json)
        .expect("the workspace-tools keys read back")
        .resolve(LOGIN_SHELL)
}

/// Defaults resolve as specified with nothing configured; `tui-user-shell`
/// populates the terminal; an explicit `workspace-tools.terminal` wins over
/// the alias, whichever layer each comes from; the other keys load from the
/// section.
///
/// @tag tui-workspace-tools
/// @spec specs/Configuration.md#workspace-tools-section
#[test]
fn test_workspace_tools_config_defaults_and_alias() {
    // Nothing configured: the login shell, no changes viewer, `{editor} .`,
    // a new window.
    let defaults = resolve(None, None);
    assert_eq!(
        defaults,
        WorkspaceTools {
            terminal: LOGIN_SHELL.to_string(),
            changes: None,
            editor: "{editor} .".to_string(),
            placement: WorkspaceToolPlacement::NewWindow,
        }
    );
    assert_eq!(defaults.command(WorkspaceTool::Changes), None);

    // The deprecated alias, in the user file, populates the terminal.
    let aliased = resolve(None, Some("tui-user-shell = \"fish -l\"\n"));
    assert_eq!(aliased.terminal, "fish -l");

    // An explicit terminal wins over the alias: in the same file, and when
    // the alias is in the more specific layer (the user file over the system
    // file), since the alias is only read when the key itself is unset.
    let same_file = resolve(
        None,
        Some("tui-user-shell = \"fish -l\"\n\n[workspace-tools]\nterminal = \"zsh -l\"\n"),
    );
    assert_eq!(same_file.terminal, "zsh -l");
    let across_layers = resolve(
        Some("[workspace-tools]\nterminal = \"zsh -l\"\n"),
        Some("tui-user-shell = \"fish -l\"\n"),
    );
    assert_eq!(across_layers.terminal, "zsh -l");

    // The other keys load from the section, layered like any other key.
    let configured = resolve(
        Some("[workspace-tools]\nchanges = \"tig\"\neditor = \"nvim\"\n"),
        Some(
            "[workspace-tools]\nchanges = \"lazygit -p {workspace}\"\n\
             placement = \"split\"\n",
        ),
    );
    assert_eq!(
        configured,
        WorkspaceTools {
            terminal: LOGIN_SHELL.to_string(),
            changes: Some("lazygit -p {workspace}".to_string()),
            editor: "nvim".to_string(),
            placement: WorkspaceToolPlacement::Split,
        }
    );
}

/// A misspelled key in `[workspace-tools]` and an unknown placement are
/// faults of their layer, each naming its key.
///
/// @tag tui-workspace-tools
/// @spec specs/Configuration.md#workspace-tools-section
#[test]
fn a_misspelled_workspace_tools_key_is_refused_by_name() {
    // The misspelled key is reported against its section, and the problem
    // names the unexpected key itself.
    for (text, key, problem) in [
        (
            "[workspace-tools]\nshell = \"sh\"\n",
            "workspace-tools",
            "shell",
        ),
        (
            "[workspace-tools]\nplacement = \"pane\"\n",
            "workspace-tools.placement",
            "",
        ),
    ] {
        let faults = parse_layer(text, Scope::User).expect_err("refused");
        let named = faults.iter().any(|fault| match fault {
            LayerFault::Key {
                key: named,
                problem: why,
            } => named == key && why.contains(problem),
            _ => false,
        });
        assert!(
            named,
            "{text:?}: a fault names {key:?} ({problem:?}): {faults:?}"
        );
    }
}
