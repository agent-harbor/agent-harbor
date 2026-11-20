// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[multiplexer.navigation]` is read from the host's own layers only
//! (`specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External
//! focus commands): a user file and the environment set it, a repository
//! layer that sets it is refused with the key named, and it does not collide
//! with the multiplexer choice `[general] multiplexer`.
//!
//! No mocks: real TOML files and real environment variables through the real
//! loader.

use ah_config_types::multiplexer_navigation::from_host_json;
use config_core::{LayerFault, Scope, load_all, loader::parse_layer, paths::Paths};

fn host_paths(dir: &std::path::Path, user: &str) -> Paths {
    let path = dir.join("config.toml");
    std::fs::write(&path, user).expect("write config");
    Paths {
        system: dir.join("nonexistent-system.toml"),
        user: path,
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// The variables of the environment form, cleared on drop.
struct EnvVars(&'static [&'static str]);

impl Drop for EnvVars {
    fn drop(&mut self) {
        for name in self.0 {
            // SAFETY: the tests that set these run serially (`serial(env)`).
            unsafe { std::env::remove_var(name) };
        }
    }
}

const FOCUS_ENV: &str = "AH_MULTIPLEXER_NAVIGATION_FOCUS_COMMAND";
const TIMEOUT_ENV: &str = "AH_MULTIPLEXER_NAVIGATION_COMMAND_TIMEOUT";

/// A user file sets the table beside the multiplexer choice: both load.
#[test]
#[serial_test::serial(env)]
fn a_user_file_sets_the_commands_beside_the_multiplexer_choice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = host_paths(
        tmp.path(),
        "[general]\nmultiplexer = \"tmux\"\n\n\
         [multiplexer.navigation]\n\
         focus-command = [\"focus-pane\", \"{host}\", \"{window_id}\", \"{pane}\"]\n\
         command-timeout = 3\n",
    );
    let resolved = load_all(&paths, None).expect("resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    assert_eq!(resolved.json["multiplexer"], "tmux");
    let navigation = from_host_json(&resolved.json).expect("valid");
    assert_eq!(
        navigation.focus_command.as_deref(),
        Some(
            &[
                "focus-pane".to_string(),
                "{host}".to_string(),
                "{window_id}".to_string(),
                "{pane}".to_string()
            ][..]
        )
    );
    assert_eq!(navigation.timeout_secs(), 3);
}

/// The environment form (`AH_` prefix, underscores, the array as JSON) sets
/// the keys and wins over the user file.
#[test]
#[serial_test::serial(env)]
fn the_environment_sets_the_commands() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = host_paths(
        tmp.path(),
        "[multiplexer.navigation]\nfocus-command = [\"from-file\"]\n",
    );
    let _vars = EnvVars(&[FOCUS_ENV, TIMEOUT_ENV]);
    // SAFETY: serial with every other test that touches the environment.
    unsafe {
        std::env::set_var(FOCUS_ENV, r#"["from-env", "{session_id}"]"#);
        std::env::set_var(TIMEOUT_ENV, "7");
    }
    let resolved = load_all(&paths, None).expect("resolve");
    let navigation = from_host_json(&resolved.json).expect("valid");
    assert_eq!(
        navigation.focus_command,
        Some(vec!["from-env".to_string(), "{session_id}".to_string()])
    );
    assert_eq!(navigation.timeout_secs(), 7);
}

/// A repository layer (and a workspace file) that sets either key is
/// refused, each key named; the host's layers load the same table.
#[test]
fn a_repository_layer_cannot_set_the_commands() {
    let text = "[multiplexer.navigation]\n\
                focus-command = [\"focus-pane\", \"{pane}\"]\n\
                locate-command = [\"locate\", \"{session_id}\"]\n";
    for scope in [Scope::Repo, Scope::RepoUser, Scope::WorkspaceFile] {
        let faults = parse_layer(text, scope).expect_err("refused");
        let keys: Vec<String> = faults
            .iter()
            .map(|fault| match fault {
                LayerFault::Key { key, .. } => key.clone(),
                other => panic!("{scope:?}: {other:?}"),
            })
            .collect();
        assert_eq!(
            keys,
            [
                "multiplexer.navigation.focus-command",
                "multiplexer.navigation.locate-command"
            ],
            "{scope:?}"
        );
    }
    for scope in [Scope::System, Scope::User] {
        parse_layer(text, scope).unwrap_or_else(|faults| panic!("{scope:?}: {faults:?}"));
    }
}

/// `ah config` validates the table's shape: a wrong type, an empty
/// command or a timeout out of bounds is a fault of the layer.
#[test]
fn a_malformed_table_is_a_fault_of_its_layer() {
    for text in [
        "[multiplexer.navigation]\nfocus-command = \"a string\"\n",
        "[multiplexer.navigation]\nfocus-command = []\n",
        "[multiplexer.navigation]\ncommand-timeout = 0\n",
        "[multiplexer.navigation]\nunknown = 1\n",
        "[multiplexer]\nother = 1\n",
    ] {
        assert!(parse_layer(text, Scope::User).is_err(), "{text}");
    }
}
