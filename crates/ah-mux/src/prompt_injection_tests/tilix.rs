// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through Tilix, and never
//! runs in the host shell (see `crate::prompt_injection_fixture`).
//!
//! Tilix takes a pane's command as one string (`--command`), splits it with
//! GLib's `g_shell_parse_argv` — no shell, no expansion — and starts the
//! result from the primary Tilix instance's own environment (tilix
//! `source/gx/tilix/terminal/terminal.d`, `ShellUtils.shellParseArgv`). The
//! test splits the `--command` value the backend handed to a stand-in
//! `tilix` the same way (`glib_shell_parse_argv`) and runs that argv from a
//! minimal environment.

use super::*;
use crate::prompt_injection_fixture::{InjectionFixture, glib_shell_parse_argv, option_value};

/// The argv Tilix would start for the `--command` of the one recorded
/// `tilix` call.
fn tilix_pane_argv(fixture: &InjectionFixture, label: &str) -> Vec<String> {
    let calls = fixture.cli_calls();
    assert_eq!(
        calls.len(),
        1,
        "{label}: one tilix call expected; {}",
        fixture.log_status()
    );
    let command = option_value(&calls[0], "--command")
        .unwrap_or_else(|| panic!("{label}: no --command; {}", fixture.log_status()));
    fixture.write_log(&format!("{label}: --command"), &format!("{command}\n"));
    glib_shell_parse_argv(&command).unwrap_or_else(|error| {
        panic!(
            "{label}: Tilix cannot split the --command string ({error}), so the agent \
             never starts; {}",
            fixture.log_status()
        )
    })
}

/// Split a pane with the agent's command line for each hostile prompt and a
/// hostile environment value, then run the argv Tilix would start. The
/// agent must get the prompt as its one argument and the value and the
/// caller's `PATH` unchanged, and nothing in them may run.
///
/// Red before the fix: the backend wrapped the already single-quoted command
/// line in another `'…'` and left the `NAME=VALUE` words and the `PATH`
/// unquoted (`build_env_wrapped_command`), so GLib's split inverted the
/// caller's quoting and broke the values apart.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_tilix_split_pane() {
    let fixture = InjectionFixture::new("tilix");
    let _env = fixture.install_fake_cli("tilix", "exit 0");
    let expected_path = std::env::var("PATH").expect("PATH is set");
    let mux = TilixMultiplexer;
    let env = fixture.pane_env();
    let opts = CommandOptions {
        cwd: None,
        env: Some(&env),
    };

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        mux.split_pane(
            None,
            None,
            SplitDirection::Vertical,
            None,
            &opts,
            Some(&command),
        )
        .unwrap_or_else(|error| {
            panic!(
                "{label}: split_pane failed: {error}; {}",
                fixture.log_status()
            )
        });
        let pane_argv = tilix_pane_argv(&fixture, label);
        fixture.run_pane(label, &pane_argv, &[]);
        fixture.assert_agent_got(label, prompt, true, Some(&expected_path));
    });
}

/// The same through `open_window`'s `init_command`, which Tilix also starts
/// from `--command` (with the caller's `PATH`, and no other variables).
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_tilix_open_window() {
    let fixture = InjectionFixture::new("tilix-window");
    let _env = fixture.install_fake_cli("tilix", "exit 0");
    let expected_path = std::env::var("PATH").expect("PATH is set");
    let mux = TilixMultiplexer;

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        let opts = WindowOptions {
            title: Some("ah-injection-test"),
            init_command: Some(&command),
            ..WindowOptions::default()
        };
        mux.open_window(&opts).unwrap_or_else(|error| {
            panic!(
                "{label}: open_window failed: {error}; {}",
                fixture.log_status()
            )
        });
        let pane_argv = tilix_pane_argv(&fixture, label);
        fixture.run_pane(label, &pane_argv, &[]);
        fixture.assert_agent_got(label, prompt, false, Some(&expected_path));
    });
}
