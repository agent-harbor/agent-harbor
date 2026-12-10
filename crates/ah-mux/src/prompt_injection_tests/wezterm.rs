// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through WezTerm, and never
//! runs in the host shell (see `crate::prompt_injection_fixture`).
//!
//! `wezterm cli split-pane -- PROG ARGS…` sends `PROG ARGS…` to the mux
//! server as an argv vector and execs it with no shell
//! (`CommandBuilder::from_argv`, <https://wezterm.org/cli/cli/split-pane.html>),
//! so the test runs exactly the words after `--` that the backend handed to
//! a stand-in `wezterm`.

use super::*;
use crate::prompt_injection_fixture::{InjectionFixture, words_after_double_dash};

/// Split a pane with the agent's command line for each hostile prompt and a
/// hostile environment value, then run the process WezTerm would start for
/// the pane. The agent must get the prompt as its one argument and the value
/// and the caller's `PATH` unchanged, and nothing in them may run.
///
/// Red before the fix: the backend wrapped the already single-quoted command
/// line in another `'…'` (`build_env_wrapped_command`) and the values in
/// `export K='V'`, and handed the result to `bash -lc`, which inverted the
/// caller's quoting.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_wezterm_split_pane() {
    let fixture = InjectionFixture::new("wezterm");
    let _env = fixture.install_fake_cli("wezterm", "echo 42");
    let expected_path = std::env::var("PATH").expect("PATH is set");
    let mux = WezTermMultiplexer {
        version: "wezterm 20240203-110809-5046fc22".to_string(),
    };
    let env = fixture.pane_env();
    let opts = CommandOptions {
        cwd: None,
        env: Some(&env),
    };

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        let pane = mux
            .split_pane(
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
        assert_eq!(pane, "42", "{label}: {}", fixture.log_status());

        let calls = fixture.cli_calls();
        let split = calls
            .iter()
            .find(|call| call.iter().any(|word| word == "split-pane"))
            .unwrap_or_else(|| panic!("{label}: no split-pane call; {}", fixture.log_status()));
        let pane_argv = words_after_double_dash(split).unwrap_or_else(|| {
            panic!(
                "{label}: split-pane names no program; {}",
                fixture.log_status()
            )
        });
        fixture.run_pane(label, &pane_argv, &[]);
        fixture.assert_agent_got(label, prompt, true, Some(&expected_path));
    });
}

/// A pane split without a command runs a login shell, from the same argv
/// form: no word of it is parsed by a shell on the way, and a hostile
/// environment value runs nothing. The value is on no command line (it
/// travels in the pane's launcher, a private file: see `crate::pane_env`),
/// and the login shell gets it unchanged: its profile records it.
#[test]
#[serial_test::serial(env)]
fn a_wezterm_pane_without_a_command_gets_its_environment_unchanged() {
    let fixture = InjectionFixture::new("wezterm-shell");
    let _env = fixture.install_fake_cli("wezterm", "echo 43");
    let mux = WezTermMultiplexer {
        version: "wezterm 20240203-110809-5046fc22".to_string(),
    };
    let env = fixture.pane_env();
    let opts = CommandOptions {
        cwd: None,
        env: Some(&env),
    };
    mux.split_pane(None, None, SplitDirection::Horizontal, None, &opts, None)
        .unwrap_or_else(|error| panic!("split_pane failed: {error}; {}", fixture.log_status()));
    let calls = fixture.cli_calls();
    let split = calls
        .iter()
        .find(|call| call.iter().any(|word| word == "split-pane"))
        .unwrap_or_else(|| panic!("no split-pane call; {}", fixture.log_status()));
    let pane_argv = words_after_double_dash(split)
        .unwrap_or_else(|| panic!("split-pane names no program; {}", fixture.log_status()));
    let value = fixture.env_value().to_string();
    assert!(
        !calls.iter().flatten().any(|word| word.contains(&value)),
        "the value must be on no command line, where any local user can read it: \
         {calls:?}; {}",
        fixture.log_status()
    );

    // A login shell runs `~/.bash_profile` first: this one records the value
    // the shell got. `run_pane` passes the test's `HOME` on, and `_env`
    // restores it.
    let home = fixture.dir().join("login home");
    std::fs::create_dir_all(&home).expect("create the login shell's home");
    let seen = fixture.dir().join("login-shell-env");
    std::fs::write(
        home.join(".bash_profile"),
        format!(
            "printf '%s' \"${}\" > {}\n",
            crate::prompt_injection_fixture::INJECTION_ENV_NAME,
            crate::utils::shell_quote(&seen.to_string_lossy())
        ),
    )
    .expect("write the login shell's profile");
    std::env::set_var("HOME", &home);

    // The login shell then reads its commands from standard input, which
    // `run_pane` closes: it exits at once.
    fixture.run_pane("login shell", &pane_argv, &[]);
    fixture.assert_nothing_injected("login shell");
    assert_eq!(
        std::fs::read_to_string(&seen).ok().as_deref(),
        Some(value.as_str()),
        "the login shell must get the value unchanged; {}",
        fixture.log_status()
    );
}

/// What a recorded `wezterm cli send-text` call types: its TEXT, read as
/// clap reads `send-text [--pane-id ID] [--no-paste] [--] [TEXT]`
/// (<https://wezterm.org/cli/cli/send-text.html>). A word that starts with
/// `-` before `--` is an option, so a TEXT that starts with `-` must follow
/// `--`.
fn wezterm_send_text_typed(fixture: &InjectionFixture, label: &str, call: &[String]) -> String {
    let start = call
        .iter()
        .position(|word| word == "send-text")
        .unwrap_or_else(|| panic!("{label}: not a send-text call; {}", fixture.log_status()))
        + 1;
    let mut words = call[start..].iter();
    let mut text = None;
    while let Some(word) = words.next() {
        match word.as_str() {
            "--" => {
                text = words.next().cloned();
                break;
            }
            "--no-paste" => {}
            "--pane-id" => {
                words.next();
            }
            option if option.starts_with('-') => panic!(
                "{label}: wezterm reads {option:?} as an option; {}",
                fixture.log_status()
            ),
            _ => text = Some(word.clone()),
        }
    }
    text.unwrap_or_else(|| panic!("{label}: send-text sends no text; {}", fixture.log_status()))
}

/// Run the agent's command line in a pane for each hostile prompt, then run
/// what the `send-text` calls type into the pane's shell. The typed line
/// must be printable ASCII up to the Enter that submits it, the agent must
/// get the prompt as its one argument, and nothing in it may run.
///
/// Red before the fix: the command line was typed as it is, so a prompt's
/// DEL or Ctrl-U reached the shell's line editor, which erases the quoting
/// around the prompt.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_wezterm_run_command() {
    let fixture = InjectionFixture::new("wezterm-run");
    let _env = fixture.install_fake_cli("wezterm", "exit 0");
    let mux = WezTermMultiplexer {
        version: "wezterm 20240203-110809-5046fc22".to_string(),
    };
    let pane: PaneId = "42".to_string();

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        mux.run_command(&pane, &command, &CommandOptions::default())
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: run_command failed: {error}; {}",
                    fixture.log_status()
                )
            });
        let typed: String = fixture
            .cli_calls()
            .iter()
            .filter(|call| call.iter().any(|word| word == "send-text"))
            .map(|call| wezterm_send_text_typed(&fixture, label, call))
            .collect();
        fixture.write_log(
            &format!("{label}: typed into the pane"),
            &format!("{typed:?}\n"),
        );
        assert!(
            typed.ends_with('\r'),
            "{label}: the typed text is never submitted: {typed:?}; {}",
            fixture.log_status()
        );
        fixture.assert_typable(label, &typed);
        let line = typed.replace('\r', "\n");
        fixture.run_pane(label, &["sh".to_string(), "-c".to_string(), line], &[]);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}
