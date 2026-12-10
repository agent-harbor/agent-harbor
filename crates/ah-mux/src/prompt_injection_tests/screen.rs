// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through GNU screen, and
//! never runs in the host shell (see `crate::prompt_injection_fixture`).
//!
//! The backend drives screen with `screen -X <command> <words…>`, and a
//! screen server does not take those words as they are: it decodes
//! `\`-escapes, substitutes `$VAR` and turns `^X` into control characters
//! ([`screen_x_arguments`] models it). A `stuff` command types the decoded
//! text into a window, whose shell then parses it; a `screen` command starts
//! the decoded words as the new window's program. These tests decode what
//! the backend handed a stand-in `screen` and run only what the window
//! would: the typed text through `sh -c`, or the program's argv.
//!
//! Not modelled: what typing does beyond the shell's parsing (the
//! terminal's line discipline, an interactive shell's line editing and
//! history expansion), and screen releases that joined `-X` words unquoted.

use super::*;
use crate::prompt_injection_fixture::InjectionFixture;

/// The arguments a GNU screen server hands the command it was sent with
/// `screen -X <words…>`.
///
/// The server wraps each word in double quotes, escaping only `"` (screen
/// `socket.c`: `DoCommandMsg`, `strncpy_escape_quote`), and splits the line
/// with the parser it reads `.screenrc` lines with (`process.c`: `Parse`).
/// Inside double quotes that parser decodes `\n`, `\r`, `\t`, `\'`, `\"`,
/// `\\`, `\$`, `\#`, `\^` and octal `\NNN` (any other backslash stays),
/// substitutes `$VAR`, `${VAR}` and `$:cap:`, and turns `^X` into the
/// control character `X & 0x1f` (`^?` into DEL): GNU screen manual,
/// "Command Syntax",
/// <https://www.gnu.org/software/screen/manual/html_node/Command-Syntax.html>.
///
/// The model's server has an empty environment, so a substitution yields
/// nothing, as an unset variable does. It works on characters, not bytes;
/// every escape these tests decode is ASCII.
fn screen_x_arguments(words: &[String]) -> Result<Vec<String>, String> {
    let line = words
        .iter()
        .map(|word| format!("\"{}\"", word.replace('"', "\\\"")))
        .collect::<Vec<_>>()
        .join(" ");
    screen_parse(&line)
}

/// A character of a variable name in screen's `$VAR` (`process.c`: `Parse`).
fn is_screen_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Screen's `Parse` (`process.c`) over one command line, with the errors
/// screen reports for a line it refuses: see [`screen_x_arguments`].
fn screen_parse(line: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = line.chars().collect();
    let mut args = Vec::new();
    let mut index = 0;
    loop {
        while index < chars.len() && matches!(chars[index], ' ' | '\t') {
            index += 1;
        }
        if index == chars.len() || matches!(chars[index], '#' | '\n') {
            return Ok(args);
        }
        let mut arg = String::new();
        let mut delim: Option<char> = None;
        while index < chars.len() {
            let c = chars[index];
            let next = chars.get(index + 1).copied();
            if Some(c) == delim {
                delim = None;
            } else if delim != Some('\'')
                && c == '\\'
                && next.is_some_and(|n| "nrt'\"\\$#^01234567".contains(n))
            {
                index += 1;
                let escaped = chars[index];
                if let Some(first_digit) = escaped.to_digit(8) {
                    // Up to three octal digits, kept to a byte as screen's
                    // `char` keeps them.
                    let mut value = first_digit;
                    for _ in 0..2 {
                        match chars.get(index + 1).and_then(|n| n.to_digit(8)) {
                            Some(digit) => {
                                index += 1;
                                value = (value << 3) | digit;
                            }
                            None => break,
                        }
                    }
                    arg.push(char::from_u32(value & 0xff).unwrap_or('\u{fffd}'));
                } else {
                    arg.push(match escaped {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => other,
                    });
                }
            } else if delim != Some('\'')
                && c == '$'
                && next.is_some_and(|n| n == '{' || n == ':' || is_screen_name_char(n))
            {
                // `$VAR`, `${VAR}` or `$:cap:`, substituted from the model's
                // empty environment: nothing.
                index += 1;
                let opener = chars[index];
                index += 1;
                while index < chars.len() {
                    let n = chars[index];
                    if (opener == '{' && n == '}') || (opener == ':' && n == ':') {
                        break;
                    }
                    if opener != '{' && opener != ':' && !is_screen_name_char(n) {
                        break;
                    }
                    index += 1;
                }
                if opener == '{' || opener == ':' {
                    if index == chars.len() {
                        let closer = if opener == '{' { '}' } else { ':' };
                        return Err(format!("Final '{closer}' missing."));
                    }
                    index += 1;
                }
                continue;
            } else if delim != Some('\'') && c == '^' && next.is_some() {
                index += 1;
                let control = chars[index];
                arg.push(if control == '?' {
                    '\u{7f}'
                } else {
                    char::from_u32(u32::from(control) & 0x1f).unwrap_or('\u{fffd}')
                });
            } else if delim.is_none() && (c == '\'' || c == '"') {
                delim = Some(c);
            } else if delim.is_none() && matches!(c, ' ' | '\t' | '\n') {
                break;
            } else {
                arg.push(c);
            }
            index += 1;
        }
        if let Some(open) = delim {
            return Err(format!("Missing {open} quote."));
        }
        if index < chars.len() {
            index += 1;
        }
        args.push(arg);
    }
}

/// Put a stand-in `screen` first on `PATH` (it accepts every call and
/// prints nothing) and leave any screen session (`$STY`), so the backend
/// lists no windows. Hold the returned guard for the whole test: dropping it
/// restores the environment.
fn install_fake_screen(fixture: &InjectionFixture) -> impl Sized {
    let environment = fixture.install_fake_cli("screen", "exit 0");
    std::env::remove_var("STY");
    environment
}

/// A working directory, created, whose path spells out `prompt` (each `/`
/// in it separates two directories): a `cd` that takes the path as one word
/// gets there, and one that does not runs what the prompt carries.
fn hostile_working_directory(fixture: &InjectionFixture, prompt: &str) -> std::path::PathBuf {
    let dir = fixture.dir().join("cwd").join(prompt);
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| {
        panic!(
            "create the working directory {dir:?}: {error}; {}",
            fixture.log_status()
        )
    });
    dir
}

/// The arguments screen decodes from the last `-X <command>` call the
/// stand-in `screen` recorded.
fn recorded_x_command(fixture: &InjectionFixture, label: &str, command: &str) -> Vec<String> {
    let calls = fixture.cli_calls();
    let words = calls
        .iter()
        .rev()
        .find_map(|call| {
            let position = call.iter().position(|word| word == "-X")?;
            (call.get(position + 1).map(String::as_str) == Some(command))
                .then(|| call[position + 1..].to_vec())
        })
        .unwrap_or_else(|| panic!("{label}: no `-X {command}` call; {}", fixture.log_status()));
    let args = screen_x_arguments(&words).unwrap_or_else(|error| {
        panic!(
            "{label}: screen refuses the `-X {command}` words ({error}), so nothing reaches \
             the window; {}",
            fixture.log_status()
        )
    });
    fixture.write_log(
        &format!("{label}: decoded -X {command}"),
        &format!("{args:#?}\n"),
    );
    args
}

/// The text the last `-X stuff` call types into the window.
fn stuffed_text(fixture: &InjectionFixture, label: &str) -> String {
    let args = recorded_x_command(fixture, label, "stuff");
    assert_eq!(
        args.len(),
        2,
        "{label}: `stuff` takes one string, screen decoded {args:?}; {}",
        fixture.log_status()
    );
    args[1].clone()
}

/// Do what the window's shell does with typed `text`: parse it as shell
/// input and run it.
fn run_typed_text(fixture: &InjectionFixture, label: &str, text: String) {
    fixture.run_pane(label, &["sh".to_string(), "-c".to_string(), text], &[]);
}

/// Split a region whose new window runs `command` in `opts.cwd`, and run
/// what screen types into that window's shell.
fn split_and_run(fixture: &InjectionFixture, label: &str, opts: &CommandOptions, command: &str) {
    let mux = ScreenMultiplexer;
    let _pane = mux
        .split_pane(
            None,
            None,
            SplitDirection::Vertical,
            None,
            opts,
            Some(command),
        )
        .unwrap_or_else(|error| {
            panic!(
                "{label}: split_pane failed: {error}; {}",
                fixture.log_status()
            )
        });
    let typed = stuffed_text(fixture, label);
    fixture.assert_typable(label, &typed);
    run_typed_text(fixture, label, typed);
}

/// The model of screen's `-X` decoding decodes escapes, substitutes
/// variables and control characters, and refuses the words screen refuses,
/// as screen's `Parse` does.
#[test]
#[serial_test::parallel(env)]
fn the_screen_x_argument_model_decodes_as_screen_parse_does() {
    fn decode(words: &[&str]) -> Result<Vec<String>, String> {
        screen_x_arguments(&words.iter().map(|word| word.to_string()).collect::<Vec<_>>())
    }

    assert_eq!(
        decode(&["stuff", r"a\\b \$HOME \^A 'q' \'"]).unwrap(),
        ["stuff", r"a\b $HOME ^A 'q' '"]
    );
    assert_eq!(
        decode(&["stuff", "$HOME${X}$:cl:^A^?\\n\\101 \\q \"x\" #"]).unwrap(),
        ["stuff", "\u{1}\u{7f}\nA \\q \"x\" #"]
    );
    assert_eq!(
        decode(&["stuff", "it'\\''s"]).unwrap(),
        ["stuff", "it'''s"],
        "screen decodes the `\\'` of a POSIX-quoted single quote"
    );
    assert_eq!(
        decode(&["stuff", "${X"]),
        Err("Final '}' missing.".to_string())
    );
    assert_eq!(
        decode(&["stuff", "trailing\\"]),
        Err("Missing \" quote.".to_string())
    );
}

/// Split a region with the agent's command line for each hostile prompt, in
/// the fixture directory, then run what screen types into the new window's
/// shell (`stuff`). The agent must get the prompt as its one argument, and
/// nothing in it may run.
///
/// Red before the fix: the backend escaped for the shell and for screen in
/// one pass (`escape_screen_shell_command`), so screen decoded each `'\''`
/// of the caller's quoting into `'''`, which inverted it inside
/// `bash -lc '…'`.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_screen_split_pane() {
    let fixture = InjectionFixture::new("screen-split");
    let _env = install_fake_screen(&fixture);
    let opts = CommandOptions {
        cwd: Some(fixture.dir()),
        env: None,
    };

    fixture.for_each_prompt(|label, prompt| {
        split_and_run(&fixture, label, &opts, &fixture.agent_command(prompt));
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Split a region with the agent's command line in a working directory
/// whose path spells out each hostile prompt. The `cd` must take the path
/// as one word: the agent, which runs only after the `cd`, must get the
/// prompt as its one argument, and nothing in the path may run.
///
/// Red before the fix: the path went into `cd '…'` unescaped.
#[test]
#[serial_test::serial(env)]
fn a_working_directory_reaches_cd_as_one_word_through_screen_split_pane() {
    let fixture = InjectionFixture::new("screen-cwd");
    let _env = install_fake_screen(&fixture);

    fixture.for_each_prompt(|label, prompt| {
        let cwd = hostile_working_directory(&fixture, prompt);
        let opts = CommandOptions {
            cwd: Some(cwd.as_path()),
            env: None,
        };
        split_and_run(&fixture, label, &opts, &fixture.agent_command(prompt));
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Run the agent's command line in an existing window for each hostile
/// prompt: screen types it into the window's shell (`stuff`). The agent
/// must get the prompt as its one argument, and nothing in it may run.
///
/// Red before the fix: the line went to `-X stuff` unescaped, and screen
/// decoded each `'\''` of the caller's quoting into `'''`.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_screen_run_command() {
    let fixture = InjectionFixture::new("screen-run");
    let _env = install_fake_screen(&fixture);
    let mux = ScreenMultiplexer;

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        mux.run_command(&"0".to_string(), &command, &CommandOptions::default())
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: run_command failed: {error}; {}",
                    fixture.log_status()
                )
            });
        let typed = stuffed_text(&fixture, label);
        fixture.assert_typable(label, &typed);
        run_typed_text(&fixture, label, typed);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Send a text that holds every sequence screen decodes in a `-X` word,
/// then, for each hostile prompt, the agent's command line and Enter.
/// Screen must type each text as it is (`send_text` sends literal text),
/// and the agent must get the prompt as its one argument, with nothing in
/// it run.
///
/// Red before the fix: the text went to `-X stuff` unescaped, so screen
/// decoded it, and refused a text that ends in a backslash.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_screen_send_text() {
    let fixture = InjectionFixture::new("screen-send");
    let _env = install_fake_screen(&fixture);
    let mux = ScreenMultiplexer;
    let pane = "0".to_string();

    let literal = r#"^C^? \n \101 \q $HOME ${HOME} $:cl: 'q' "q" # trailing\"#;
    mux.send_text(&pane, literal)
        .unwrap_or_else(|error| panic!("send_text failed: {error}; {}", fixture.log_status()));
    assert_eq!(
        stuffed_text(&fixture, "literal text"),
        literal,
        "send_text must type the text as it is; {}",
        fixture.log_status()
    );

    fixture.for_each_prompt(|label, prompt| {
        let line = format!("{}\n", fixture.agent_command(prompt));
        mux.send_text(&pane, &line).unwrap_or_else(|error| {
            panic!(
                "{label}: send_text failed: {error}; {}",
                fixture.log_status()
            )
        });
        let typed = stuffed_text(&fixture, label);
        assert_eq!(
            typed,
            line,
            "{label}: send_text must type the text as it is; {}",
            fixture.log_status()
        );
        run_typed_text(&fixture, label, typed);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}

/// Start a session with the agent's command line for each hostile prompt,
/// from inside a screen session (the line is typed into the current
/// window) and from outside one (a new detached session, the line typed
/// into its window). The agent must get the prompt as its one argument,
/// and nothing in it may run.
///
/// Red before the fix: the line went to `-X stuff` unescaped.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_screen_start_session() {
    let fixture = InjectionFixture::new("screen-session");
    let _env = install_fake_screen(&fixture);
    let mux = ScreenMultiplexer;

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        for (case, sty) in [
            ("inside a session", Some("4242.ah-injection-test")),
            ("in a new session", None),
        ] {
            let label = format!("{label} {case}");
            match sty {
                Some(sty) => std::env::set_var("STY", sty),
                None => std::env::remove_var("STY"),
            }
            // A record of the case before must not stand in for this one.
            fixture.reset_records();
            mux.start_session(
                "ah-injection-test",
                Some(command.as_str()),
                &WindowOptions::default(),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: start_session failed: {error}; {}",
                    fixture.log_status()
                )
            });
            let typed = stuffed_text(&fixture, &label);
            fixture.assert_typable(&label, &typed);
            run_typed_text(&fixture, &label, typed);
            fixture.assert_agent_got(&label, prompt, false, None);
        }
    });
}

/// Open a window that runs the agent's command line for each hostile
/// prompt, in a working directory whose path spells out the prompt: screen
/// starts the decoded words after the title (`sh -c <script>`) as the
/// window's program. The agent must get the prompt as its one argument,
/// and nothing in the prompt or the path may run.
///
/// Green before the fix as well: this path already escaped each word for
/// screen and quoted the working directory for `sh`; the test guards that.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_screen_open_window() {
    let fixture = InjectionFixture::new("screen-window");
    let _env = install_fake_screen(&fixture);
    let mux = ScreenMultiplexer;

    fixture.for_each_prompt(|label, prompt| {
        let command = fixture.agent_command(prompt);
        let cwd = hostile_working_directory(&fixture, prompt);
        let opts = WindowOptions {
            title: Some("ah-injection-test"),
            cwd: Some(cwd.as_path()),
            init_command: Some(command.as_str()),
            ..WindowOptions::default()
        };
        let _window = mux.open_window(&opts).unwrap_or_else(|error| {
            panic!(
                "{label}: open_window failed: {error}; {}",
                fixture.log_status()
            )
        });
        let args = recorded_x_command(&fixture, label, "screen");
        assert_eq!(
            args.get(1..3),
            Some(&["-t".to_string(), "ah-injection-test".to_string()][..]),
            "{label}: the window must be titled; {}",
            fixture.log_status()
        );
        fixture.run_pane(label, &args[3..], &[]);
        fixture.assert_agent_got(label, prompt, false, None);
    });
}
