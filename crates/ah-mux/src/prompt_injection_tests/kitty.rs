// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through kitty, and never
//! runs in the host shell (see `crate::prompt_injection_fixture`).
//!
//! Two paths start the agent:
//!
//! * `split_pane` runs `kitty @ launch … -- PROG ARGS…`. kitty starts the
//!   words after `--` as an argv, with no shell; it replaces only words that
//!   are exactly one of its placeholders (`@selection`, …). Each
//!   `--env NAME=VALUE` option sets a variable after kitty's own processing:
//!   blanks are stripped, and `$NAME`/`${NAME}` in the value are expanded
//!   (<https://sw.kovidgoyal.net/kitty/launch/>).
//! * `run_command` types the command line into the pane's shell with
//!   `kitty @ send-text`. kitty decodes a TEXT argument by Python and ANSI-C
//!   escape rules first (`\'` becomes `'`), but sends `--stdin` as is
//!   (<https://sw.kovidgoyal.net/kitty/remote-control/#kitten-send-text>).
//!   The shell then reads the typed line; the test runs it with `sh -c`, a
//!   typed carriage return being the newline the terminal gives the shell.
//!
//! The tests run what kitty would start or type, following those rules, from
//! the calls the backend made to a stand-in `kitty`.

use super::*;
use crate::prompt_injection_fixture::{InjectionFixture, words_after_double_dash};

/// The pane id the stand-in `kitty` answers a `launch` with.
const FAKE_WINDOW_ID: &str = "7";

/// The file the stand-in `kitty` saves a `send-text` call's standard input
/// to.
const SEND_TEXT_STDIN: &str = "kitty-send-text-stdin";

/// kitty's placeholders for `launch` arguments: a word that is exactly one
/// of them is replaced (<https://sw.kovidgoyal.net/kitty/launch/>).
const LAUNCH_PLACEHOLDERS: &[&str] = &[
    "@selection",
    "@active-kitty-window-id",
    "@line-count",
    "@input-line-number",
    "@scrolled-by",
    "@cursor-x",
    "@cursor-y",
    "@first-line-on-screen",
    "@last-line-on-screen",
];

/// The body of the stand-in `kitty`: `launch` prints a window id, and
/// `send-text` saves its standard input (the text of `--stdin`).
fn fake_kitty_script(fixture: &InjectionFixture) -> String {
    let records = fixture.dir().display();
    format!(
        "sub=\n\
         for arg in \"$@\"; do\n\
         \x20 case \"$arg\" in launch|send-text) sub=$arg; break ;; esac\n\
         done\n\
         case \"$sub\" in\n\
         \x20 launch) echo {FAKE_WINDOW_ID} ;;\n\
         \x20 send-text) cat > '{records}/{SEND_TEXT_STDIN}' ;;\n\
         esac"
    )
}

/// The environment of the kitty process in the model: the minimal one the
/// fixture starts a pane from.
fn kitty_process_env() -> Vec<(String, String)> {
    let mut env = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
    if let Ok(home) = std::env::var("HOME") {
        env.push(("HOME".to_string(), home));
    }
    env
}

/// kitty's `expandvars` of a `launch --env` value: `$NAME` and `${NAME}`
/// (`NAME` made of `[A-Za-z0-9_]`) become the variable from `kitty_env`, a
/// name kitty does not know stays as written, and `$$` is a literal `$`.
fn kitty_expandvars(value: &str, kitty_env: &[(String, String)]) -> String {
    let lookup =
        |name: &str| kitty_env.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut expanded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(dollar) = rest.find('$') {
        expanded.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            expanded.push('$');
            rest = tail;
            continue;
        }
        if let Some(braced) = after.strip_prefix('{') {
            let end = braced.find(|c: char| !is_name(c)).unwrap_or(braced.len());
            if end > 0 && braced[end..].starts_with('}') {
                let name = &braced[..end];
                match lookup(name) {
                    Some(found) => expanded.push_str(&found),
                    None => expanded.push_str(&rest[dollar..dollar + 3 + end]),
                }
                rest = &braced[end + 1..];
                continue;
            }
        } else {
            let end = after.find(|c: char| !is_name(c)).unwrap_or(after.len());
            if end > 0 {
                let name = &after[..end];
                match lookup(name) {
                    Some(found) => expanded.push_str(&found),
                    None => expanded.push_str(&rest[dollar..dollar + 1 + end]),
                }
                rest = &after[end..];
                continue;
            }
        }
        expanded.push('$');
        rest = after;
    }
    expanded.push_str(rest);
    expanded
}

/// kitty's processing of one `launch --env` value (kitty/options/utils.py
/// `env`): strip blanks, split at the first `=`, strip both parts, expand
/// the value. `None` for an option that sets nothing (an empty name, or no
/// `=`, which removes the variable).
fn kitty_launch_env(option: &str, kitty_env: &[(String, String)]) -> Option<(String, String)> {
    let (name, value) = option.trim().split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((name.to_string(), kitty_expandvars(value.trim(), kitty_env)))
}

/// The process kitty starts for a recorded `launch` call: the words after
/// `--` as its argv, and the variables its `--env` options set.
fn kitty_launch_pane(
    fixture: &InjectionFixture,
    label: &str,
    call: &[String],
) -> (Vec<String>, Vec<(String, String)>) {
    let argv = words_after_double_dash(call)
        .unwrap_or_else(|| panic!("{label}: launch names no program; {}", fixture.log_status()));
    for word in &argv {
        assert!(
            !LAUNCH_PLACEHOLDERS.contains(&word.as_str()),
            "{label}: kitty would replace the launch word {word:?}; {}",
            fixture.log_status()
        );
    }
    let options_end = call.iter().position(|word| word == "--").unwrap_or(call.len());
    let kitty_env = kitty_process_env();
    let mut pane_env = Vec::new();
    let mut words = call[..options_end].iter();
    while let Some(word) = words.next() {
        let option = if word == "--env" {
            words.next().cloned()
        } else {
            word.strip_prefix("--env=").map(str::to_string)
        };
        if let Some(option) = option {
            pane_env.extend(kitty_launch_env(&option, &kitty_env));
        }
    }
    (argv, pane_env)
}

/// kitty's decoding of a `send-text` TEXT argument (ANSI-C escapes, as in a
/// shell's `$'…'`): `\a \b \e \E \f \n \r \t \v \\ \' \" \?`, octal `\NNN`,
/// `\xHH`, `\uHHHH`, `\UHHHHHHHH` and `\cX`; any other backslash stays.
fn kitty_expand_ansi_c_escapes(text: &str) -> String {
    fn take_digits(
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
        radix: u32,
        max: usize,
        first: Option<u32>,
    ) -> (u32, usize) {
        let (mut value, mut count) = (first.unwrap_or(0), usize::from(first.is_some()));
        while count < max {
            match chars.peek().and_then(|c| c.to_digit(radix)) {
                Some(digit) => {
                    value = value * radix + digit;
                    count += 1;
                    chars.next();
                }
                None => break,
            }
        }
        (value, count)
    }

    let mut decoded = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            decoded.push(c);
            continue;
        }
        let Some(escape) = chars.next() else {
            decoded.push('\\');
            break;
        };
        match escape {
            'a' => decoded.push('\x07'),
            'b' => decoded.push('\x08'),
            'e' | 'E' => decoded.push('\x1b'),
            'f' => decoded.push('\x0c'),
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' => decoded.push('\t'),
            'v' => decoded.push('\x0b'),
            '\\' | '\'' | '"' | '?' => decoded.push(escape),
            '0'..='7' => {
                let (value, _) = take_digits(&mut chars, 8, 3, escape.to_digit(8));
                decoded.extend(char::from_u32(value));
            }
            'x' | 'u' | 'U' => {
                let max = match escape {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                match take_digits(&mut chars, 16, max, None) {
                    (_, 0) => {
                        decoded.push('\\');
                        decoded.push(escape);
                    }
                    (value, _) => decoded.extend(char::from_u32(value)),
                }
            }
            'c' => match chars.next() {
                Some(control) => decoded.extend(char::from_u32(u32::from(control) & 0x1f)),
                None => decoded.push_str("\\c"),
            },
            other => {
                decoded.push('\\');
                decoded.push(other);
            }
        }
    }
    decoded
}

/// What a recorded `send-text` call types into the pane: its standard input
/// as is when it has `--stdin`, then its TEXT arguments joined by blanks and
/// decoded (`kitty_expand_ansi_c_escapes`).
fn kitty_send_text_typed(fixture: &InjectionFixture, label: &str, call: &[String]) -> String {
    let start = call
        .iter()
        .position(|word| word == "send-text")
        .unwrap_or_else(|| panic!("{label}: not a send-text call; {}", fixture.log_status()))
        + 1;
    let mut from_stdin = false;
    let mut text_args: Vec<&str> = Vec::new();
    let mut words = call[start..].iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--" => {
                text_args.extend(words.by_ref().map(String::as_str));
            }
            "--stdin" => from_stdin = true,
            "--all" | "--exclude-active" => {}
            "--match" | "-m" | "--match-tab" | "-t" | "--bracketed-paste" => {
                words.next();
            }
            "--from-file" => panic!("{label}: send-text reads a file; {}", fixture.log_status()),
            option if option.starts_with("--") && option.contains('=') => {}
            _ => {
                text_args.push(word);
                text_args.extend(words.by_ref().map(String::as_str));
            }
        }
    }
    let mut typed = String::new();
    if from_stdin {
        let stdin = std::fs::read(fixture.dir().join(SEND_TEXT_STDIN)).unwrap_or_default();
        typed.push_str(&String::from_utf8_lossy(&stdin));
    }
    typed.push_str(&kitty_expand_ansi_c_escapes(&text_args.join(" ")));
    fixture.write_log(
        &format!("{label}: typed into the pane"),
        &format!("{typed:?}\n"),
    );
    typed
}

/// Run what a recorded `send-text` call types, the way the pane's shell
/// reads it: the line must end with the carriage return that submits it,
/// and every carriage return is the newline the terminal hands the shell.
fn run_typed_line(fixture: &InjectionFixture, label: &str, call: &[String]) {
    let typed = kitty_send_text_typed(fixture, label, call);
    assert!(
        typed.ends_with('\r'),
        "{label}: the typed text is never submitted: {typed:?}; {}",
        fixture.log_status()
    );
    fixture.assert_typable(label, &typed);
    let line = typed.replace('\r', "\n");
    fixture.run_pane(label, &["sh".to_string(), "-c".to_string(), line], &[]);
}

/// The `send-text` call among the recorded calls.
fn send_text_call(fixture: &InjectionFixture, label: &str) -> Vec<String> {
    fixture
        .cli_calls()
        .into_iter()
        .find(|call| call.iter().any(|word| word == "send-text"))
        .unwrap_or_else(|| panic!("{label}: no send-text call; {}", fixture.log_status()))
}

/// The escape model decodes what kitty decodes, in particular `\'` (which
/// unquotes a POSIX-quoted word) and the control-character forms.
#[test]
#[serial_test::parallel(env)]
fn the_kitty_send_text_model_decodes_escapes_as_kitty_does() {
    assert_eq!(kitty_expand_ansi_c_escapes("'it'\\''s'"), "'it'''s'");
    assert_eq!(
        kitty_expand_ansi_c_escapes("\\x41\\101\\u00e9\\cU\\q\\"),
        "AA\u{e9}\x15\\q\\"
    );
    assert_eq!(
        kitty_expand_ansi_c_escapes("a\\nb\\r\\t\\e"),
        "a\nb\r\t\x1b"
    );
    let env = vec![("HOME".to_string(), "/h".to_string())];
    assert_eq!(
        kitty_expandvars("$HOME ${HOME} $$HOME $NOPE $(x) $", &env),
        "/h /h $HOME $NOPE $(x) $"
    );
    assert_eq!(
        kitty_launch_env("  K = a b  ", &env),
        Some(("K".to_string(), "a b".to_string()))
    );
    assert_eq!(kitty_launch_env("=x", &env), None);
}

/// Split a pane with the agent's command line for each hostile prompt and a
/// hostile environment value, then run the process kitty would start for
/// the pane. The agent must get the prompt as its one argument and the value
/// unchanged, and nothing in them may run.
///
/// The command reached `bash -c` as one argv word before the fix as well;
/// the values went through kitty's `--env`, which keeps this value (no
/// leading or trailing blank, no `$NAME`). Since the fix they travel as
/// `NAME=VALUE` words to `env(1)`, which keeps any value.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_kitty_split_pane() {
    let fixture = InjectionFixture::new("kitty-split");
    let _env = fixture.install_fake_cli("kitty", &fake_kitty_script(&fixture));
    let kitty = KittyMultiplexer { socket_path: None };
    let env = fixture.pane_env();
    let opts = CommandOptions {
        cwd: None,
        env: Some(&env),
    };
    let target: PaneId = "3".to_string();

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        let pane = kitty
            .split_pane(
                None,
                Some(&target),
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
        assert_eq!(pane, FAKE_WINDOW_ID, "{label}: {}", fixture.log_status());

        let calls = fixture.cli_calls();
        let launch = calls
            .iter()
            .find(|call| call.iter().any(|word| word == "launch"))
            .unwrap_or_else(|| panic!("{label}: no launch call; {}", fixture.log_status()));
        let (argv, pane_env) = kitty_launch_pane(&fixture, label, launch);
        fixture.run_pane(label, &argv, &pane_env);
        fixture.assert_agent_got(label, prompt, true, None);
    });
}

/// Run the agent's command line in an existing pane for each hostile
/// prompt, then run what kitty would type into the pane's shell. The agent
/// must get the prompt as its one argument, and nothing in it may run.
///
/// Red before the fix: the line went to `send-text` as a TEXT argument,
/// which kitty decodes, so the caller's `'\''` became `'''` and the prompt
/// reached the shell unquoted.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_kitty_run_command() {
    let fixture = InjectionFixture::new("kitty-run");
    let _env = fixture.install_fake_cli("kitty", &fake_kitty_script(&fixture));
    let kitty = KittyMultiplexer { socket_path: None };
    let pane: PaneId = "1".to_string();
    let opts = CommandOptions {
        cwd: Some(fixture.dir()),
        env: None,
    };

    fixture.for_each_prompt(|label, prompt| {
        let _ = std::fs::remove_file(fixture.dir().join(SEND_TEXT_STDIN));
        let command = fixture.agent_command(prompt);
        kitty.run_command(&pane, &command, &opts).unwrap_or_else(|error| {
            panic!(
                "{label}: run_command failed: {error}; {}",
                fixture.log_status()
            )
        });
        let call = send_text_call(&fixture, label);
        run_typed_line(&fixture, label, &call);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Run `command` in a pane with `run_command` from `cwd`, then run what
/// kitty would type into the pane's shell.
fn run_command_and_type(
    fixture: &InjectionFixture,
    label: &str,
    cwd: &std::path::Path,
    command: &str,
) {
    let kitty = KittyMultiplexer { socket_path: None };
    let pane: PaneId = "1".to_string();
    let opts = CommandOptions {
        cwd: Some(cwd),
        env: None,
    };
    kitty.run_command(&pane, command, &opts).unwrap_or_else(|error| {
        panic!(
            "{label}: run_command failed: {error}; {}",
            fixture.log_status()
        )
    });
    let call = send_text_call(fixture, label);
    run_typed_line(fixture, label, &call);
}

/// A working directory reaches `cd` as one word: a directory whose name
/// holds blanks, a single quote, `$(…)` and `;` is entered, and nothing in
/// its name runs.
///
/// Red before the fix: the directory was typed after `cd ` unquoted, so its
/// `$(…)` ran in the pane's shell.
#[test]
#[serial_test::serial(env)]
fn a_working_directory_reaches_cd_as_one_word_through_kitty_run_command() {
    let fixture = InjectionFixture::new("kitty-cwd");
    let _env = fixture.install_fake_cli("kitty", &fake_kitty_script(&fixture));
    // Relative to the pane's starting directory, the fixture directory.
    let injected = fixture.dir().join("cwd-pwned");
    let work_dir = fixture.dir().join("work dir 'q' $(touch cwd-pwned) ;x");
    std::fs::create_dir(&work_dir).expect("create the hostile working directory");
    let label = "hostile working directory";
    // A prompt with no single quote, so only the directory can misbehave.
    let prompt = "plain prompt";

    run_command_and_type(&fixture, label, &work_dir, &fixture.agent_command(prompt));
    assert!(
        !injected.exists(),
        "{label}: the directory name ran a command in the pane's shell; {}",
        fixture.log_status()
    );
    fixture.assert_agent_got(label, prompt, false, None);
}

/// A prompt with an even number of single quotes runs nothing either.
///
/// Red before the fix, with the command run: kitty decoded the caller's
/// `'\''` into `'''`, which left the prompt's `$(…)` outside the quotes, and
/// the pane's shell ran it. (A prompt with an odd number of quotes, as the
/// fixture's, came out with an unterminated quote instead, so the shell ran
/// nothing, the agent included.)
#[test]
#[serial_test::serial(env)]
fn a_prompt_with_balanced_quotes_runs_nothing_through_kitty_run_command() {
    let fixture = InjectionFixture::new("kitty-balanced");
    let _env = fixture.install_fake_cli("kitty", &fake_kitty_script(&fixture));
    let injected = fixture.dir().join("prompt-pwned");
    let label = "balanced quotes";
    let prompt = format!("don't stop; $(touch {}) won't", injected.display());

    run_command_and_type(
        &fixture,
        label,
        fixture.dir(),
        &fixture.agent_command(&prompt),
    );
    assert!(
        !injected.exists(),
        "{label}: the prompt ran a command in the pane's shell; {}",
        fixture.log_status()
    );
    fixture.assert_agent_got(label, &prompt, false, None);
}
