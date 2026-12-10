// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through Zellij, and never
//! runs in the host shell (see `crate::prompt_injection_fixture`).
//!
//! Zellij starts a pane's process from an argv: `zellij run -- PROG ARGS…`
//! and `zellij action new-tab -- PROG ARGS…` hand `PROG ARGS…` to the server
//! as a command and its arguments, with no shell
//! (<https://zellij.dev/documentation/cli-actions#run>), so those tests run
//! exactly the words after `--` that the backend handed to a stand-in
//! `zellij`. `run_command` instead types a line into the pane's interactive
//! shell (`zellij action write-chars`, then Enter): its test models that
//! shell with `sh -c <typed line>`, which parses the line the way any POSIX
//! shell at a prompt does.
//!
//! The backend sets a pane's environment on the `zellij` client process
//! (`Command::env`); a Zellij server starts panes from its own environment,
//! not the client's, so the stand-in records the value the client got, and
//! the pane process is run without it.

use super::*;
use crate::prompt_injection_fixture::{
    INJECTION_ENV_NAME, InjectionFixture, words_after_double_dash,
};

/// The session every call targets: the stand-in lists it as existing.
const SESSION: &str = "ah-injection";

/// The pane id the stand-in `zellij run` prints.
const RUN_PANE: &str = "terminal_7";

/// A stand-in `zellij` that answers what the backend reads back: the session
/// list (`list-sessions --short`), empty JSON listings (`list-tabs`,
/// `list-panes`: no client attached, so no pane is waited for) and the id of
/// the pane `run` opened. It also records the value of
/// [`INJECTION_ENV_NAME`] whenever it was started with it, in
/// `<fixture>/zellij-env`.
fn fake_zellij(fixture: &InjectionFixture) -> String {
    let records = fixture.dir().display().to_string();
    format!(
        "if [ \"${{{INJECTION_ENV_NAME}+set}}\" = set ]; then\n\
         \x20 printf '%s' \"${INJECTION_ENV_NAME}\" > '{records}/zellij-env'\n\
         fi\n\
         case \"$1\" in\n\
         \x20 list-sessions) printf '%s\\n' '{SESSION}' ;;\n\
         \x20 --session)\n\
         \x20   case \"$3\" in\n\
         \x20     run) printf '%s\\n' '{RUN_PANE}' ;;\n\
         \x20     action) case \"$4\" in list-tabs|list-panes) printf '[]\\n' ;; esac ;;\n\
         \x20   esac ;;\n\
         esac\n\
         exit 0"
    )
}

/// The value the stand-in `zellij` was started with, if any call had it.
fn value_zellij_got(fixture: &InjectionFixture) -> Option<String> {
    std::fs::read(fixture.dir().join("zellij-env"))
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The first recorded call `--session <name> <words…>` (`["run"]`,
/// `["action", "new-tab"]`, …).
fn find_call<'a>(calls: &'a [Vec<String>], words: &[&str]) -> Option<&'a Vec<String>> {
    calls.iter().find(|call| {
        call.len() >= 2 + words.len()
            && call[0] == "--session"
            && call[2..2 + words.len()].iter().zip(words).all(|(word, want)| word == want)
    })
}

/// Split a pane with the agent's command line for each hostile prompt and a
/// hostile environment value, then run the process Zellij would start for
/// the pane (the words after `--` of `zellij run`). The agent must get the
/// prompt as its one argument, nothing in the prompt or the value may run,
/// and the value must reach the `zellij` client unchanged.
///
/// Green before the fix too: `split_pane` already passed the command line as
/// one word of an argv (`run -- sh -lc <cmd>`) and the environment through
/// `Command::env`. The test keeps it that way.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_zellij_split_pane() {
    let fixture = InjectionFixture::new("zellij");
    let _env = fixture.install_fake_cli("zellij", &fake_zellij(&fixture));
    // Inside a Zellij session the backend would target that session instead.
    std::env::remove_var("ZELLIJ_SESSION_NAME");
    let mux = ZellijMultiplexer;
    let session: WindowId = SESSION.to_string();
    let env = fixture.pane_env();
    let opts = CommandOptions {
        cwd: None,
        env: Some(&env),
    };

    fixture.for_each_prompt(|label, prompt| {
        let _ = std::fs::remove_file(fixture.dir().join("zellij-env"));
        let command = fixture.agent_command(prompt);
        let pane = mux
            .split_pane(
                Some(&session),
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
        assert_eq!(
            pane,
            format!("{SESSION}.{RUN_PANE}"),
            "{label}: {}",
            fixture.log_status()
        );

        let calls = fixture.cli_calls();
        let run = find_call(&calls, &["run"])
            .unwrap_or_else(|| panic!("{label}: no `zellij run` call; {}", fixture.log_status()));
        let pane_argv = words_after_double_dash(run).unwrap_or_else(|| {
            panic!(
                "{label}: `zellij run` names no program; {}",
                fixture.log_status()
            )
        });
        assert_eq!(
            pane_argv.last(),
            Some(&command),
            "{label}: the command line must be one word of the pane's argv, unchanged; {}",
            fixture.log_status()
        );
        assert_eq!(
            value_zellij_got(&fixture).as_deref(),
            Some(fixture.env_value()),
            "{label}: the environment value must reach `zellij run` unchanged; {}",
            fixture.log_status()
        );
        fixture.run_pane(label, &pane_argv, &[]);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Open a window (a tab of an existing session) whose command is the
/// agent's command line, for each hostile prompt, then run the process
/// Zellij would start for the tab (the words after `--` of `new-tab`).
///
/// Green before the fix too: `open_window` already passed the command line
/// as one word of an argv (`new-tab -- sh -c <cmd>`).
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_zellij_open_window() {
    let fixture = InjectionFixture::new("zellij-tab");
    let _env = fixture.install_fake_cli("zellij", &fake_zellij(&fixture));
    std::env::remove_var("ZELLIJ_SESSION_NAME");
    let mux = ZellijMultiplexer;
    let env = fixture.pane_env();

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        let opts = WindowOptions {
            title: Some(SESSION),
            init_command: Some(&command),
            env: Some(&env),
            ..WindowOptions::default()
        };
        let window = mux.open_window(&opts).unwrap_or_else(|error| {
            panic!(
                "{label}: open_window failed: {error}; {}",
                fixture.log_status()
            )
        });
        assert_eq!(window, SESSION, "{label}: {}", fixture.log_status());

        let calls = fixture.cli_calls();
        let new_tab = find_call(&calls, &["action", "new-tab"]).unwrap_or_else(|| {
            panic!(
                "{label}: no `zellij action new-tab` call; {}",
                fixture.log_status()
            )
        });
        let pane_argv = words_after_double_dash(new_tab).unwrap_or_else(|| {
            panic!(
                "{label}: `new-tab` names no program; {}",
                fixture.log_status()
            )
        });
        fixture.run_pane(label, &pane_argv, &[]);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Run the agent's command line in an existing pane, for each hostile
/// prompt: the backend types `sh -lc <command line>` into the pane's shell
/// and presses Enter. The test runs the typed line the way the pane's shell
/// parses it (`sh -c <line>`). The agent must get the prompt as its one
/// argument, and nothing in it may run.
///
/// Red before the fix: the backend typed `sh -lc {cmd}` with the command
/// line spliced in unquoted, so the pane's shell split it into words and
/// `sh -lc` ran only the first one (the agent, with no argument at all),
/// while the caller's quoting of the prompt was consumed by the wrong shell.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_zellij_run_command() {
    let fixture = InjectionFixture::new("zellij-run");
    let _env = fixture.install_fake_cli("zellij", &fake_zellij(&fixture));
    std::env::remove_var("ZELLIJ_SESSION_NAME");
    let mux = ZellijMultiplexer;
    let pane: PaneId = format!("{SESSION}.{RUN_PANE}");

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        mux.run_command(&pane, &command, &CommandOptions::default())
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: run_command failed: {error}; {}",
                    fixture.log_status()
                )
            });

        let calls = fixture.cli_calls();
        let write_chars = find_call(&calls, &["action", "write-chars"])
            .unwrap_or_else(|| panic!("{label}: no `write-chars` call; {}", fixture.log_status()));
        assert_eq!(
            write_chars.len(),
            5,
            "{label}: `write-chars` must type exactly one argument; {}",
            fixture.log_status()
        );
        assert!(
            find_call(&calls, &["action", "write", "13"]).is_some(),
            "{label}: the typed line must be submitted with Enter; {}",
            fixture.log_status()
        );
        let typed = write_chars[4].clone();
        fixture.assert_typable(label, &typed);
        fixture.run_pane(label, &["sh".to_string(), "-c".to_string(), typed], &[]);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// A stand-in `zellij` for `start_session` from outside Zellij: it lists the
/// session only once `attach --create-background` has created it (the file
/// `created`); every other call succeeds and prints nothing.
fn fake_zellij_creating_sessions(created: &std::path::Path) -> String {
    let created = created.display();
    format!(
        "case \"$1\" in\n\
         \x20 list-sessions) if [ -e '{created}' ]; then printf '%s\\n' '{SESSION}'; fi ;;\n\
         \x20 attach) if [ \"$2\" = --create-background ]; then : > '{created}'; fi ;;\n\
         esac\n\
         exit 0"
    )
}

/// Start a session with the agent's command line as its first command, for
/// each hostile prompt, from inside Zellij (`inside_zellij`:
/// `$ZELLIJ_SESSION_NAME` set, where the backend types the line into the
/// current pane) or from outside (where it creates the session in the
/// background, types the line into it, then attaches, to the stand-in,
/// which returns at once). The test runs the typed line the way the pane's
/// shell parses it.
fn check_zellij_start_session(backend: &'static str, inside_zellij: bool) {
    let fixture = InjectionFixture::new(backend);
    let created = fixture.dir().join("zellij-session-created");
    let _env = fixture.install_fake_cli("zellij", &fake_zellij_creating_sessions(&created));
    let mux = ZellijMultiplexer;
    if inside_zellij {
        std::env::set_var("ZELLIJ_SESSION_NAME", SESSION);
    } else {
        std::env::remove_var("ZELLIJ_SESSION_NAME");
    }

    fixture.for_each_prompt(|label, prompt| {
        let _ = std::fs::remove_file(&created);
        let command = fixture.agent_command(prompt);
        mux.start_session(SESSION, Some(&command), &WindowOptions::default())
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: start_session failed: {error}; {}",
                    fixture.log_status()
                )
            });

        let calls = fixture.cli_calls();
        assert_eq!(
            calls.iter().any(|call| call.iter().any(|word| word == "--create-background")),
            !inside_zellij,
            "{label}: a session must be created exactly when the caller is outside Zellij; {}",
            fixture.log_status()
        );
        let typed: Vec<&Vec<String>> = calls
            .iter()
            .filter(|call| call.iter().any(|word| word == "write-chars"))
            .collect();
        assert_eq!(
            typed.len(),
            1,
            "{label}: the command line must be typed by one `write-chars` call; {}",
            fixture.log_status()
        );
        let call = typed[0];
        let position = call.iter().position(|word| word == "write-chars").unwrap_or(0);
        assert_eq!(
            call.len(),
            position + 2,
            "{label}: `write-chars` must type exactly one argument; {}",
            fixture.log_status()
        );
        let line = call[position + 1].clone();
        assert!(
            line.ends_with('\n'),
            "{label}: the typed line is never submitted: {line:?}; {}",
            fixture.log_status()
        );
        fixture.assert_typable(label, &line);
        fixture.run_pane(label, &["sh".to_string(), "-c".to_string(), line], &[]);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// `start_session` from inside Zellij types the agent's command line into
/// the current pane (see [`check_zellij_start_session`]).
///
/// Red before the fix: the command line was typed as it is, so a prompt's
/// DEL or Ctrl-U reached the shell's line editor, which erases the quoting
/// around the prompt.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_zellij_start_session_inside_zellij() {
    check_zellij_start_session("zellij-start-inside", true);
}

/// `start_session` from outside Zellij creates the session, then types the
/// agent's command line into it (see [`check_zellij_start_session`]).
///
/// Red before the fix, as from inside Zellij.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_zellij_start_session_new_session() {
    check_zellij_start_session("zellij-start-new", false);
}
