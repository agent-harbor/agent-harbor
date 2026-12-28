// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A pane runs its command, sets its variables and starts in its directory as
//! they were given, whatever characters they contain. A workspace tool's
//! command is a `/bin/sh -c '<script>'` line, so it always has quotes and
//! newlines.
//!
//! Each terminal is a real one: a `wezterm-mux-server` on a private socket, a
//! kitty on an X server of its own, and a GNU screen session in a private
//! `SCREENDIR`. A missing program fails the tests.

#![cfg(all(
    target_os = "linux",
    feature = "kitty",
    feature = "screen",
    feature = "wezterm"
))]
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_mux::detection::is_in_wezterm;
use ah_mux::screen::screen_command;
use ah_mux::utils::build_env_wrapped_command;
use ah_mux::wezterm::wezterm_command;
use ah_mux::{KittyMultiplexer, ScreenMultiplexer, WezTermMultiplexer};
use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection, WindowOptions};
use ah_process_output::ReliableOutput as _;

#[path = "common/basic_environment.rs"]
mod basic_environment;
#[path = "common/kitty_server.rs"]
mod kitty_server;
#[path = "common/odd_names.rs"]
mod odd_names;
#[path = "common/wezterm_server.rs"]
mod wezterm_server;

use basic_environment::{basic_variables, keep_only_basic_variables, set_canary};
use odd_names::{ODD_NAMES, OddNames};

/// Generous, for a loaded host: only a command that never runs uses it up.
const TIMEOUT: Duration = Duration::from_secs(60);

/// Poll until `file` exists, up to `deadline`. A writer renames its file into
/// place, so what is read is whole.
fn read_when_written(file: &Path, deadline: Instant) -> Option<String> {
    while !file.exists() {
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(std::fs::read_to_string(file).expect("read the answer"))
}

/// Something a pane is given and the answer expected from the pane.
struct Case {
    about: String,
    answer: PathBuf,
    expected: String,
}

/// Every case's answer must arrive and no part of a name may have run as a
/// command. All cases are reported together.
fn assert_all_arrive(names: &OddNames, cases: &[Case], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let mut report = String::new();
    for case in cases {
        let answer = read_when_written(&case.answer, deadline);
        if answer.as_deref() != Some(&case.expected) {
            report.push_str(&format!(
                "{}: expected {:?}, got {answer:?}\n",
                case.about, case.expected
            ));
        }
    }
    let marks = names.marks();
    assert!(
        report.is_empty() && marks.is_empty(),
        "{report}ran as commands: {marks:?}"
    );
}

/// A command that answers with `$AH_VALUE` and its directory in `file`, a path
/// without special characters. A variable it should not have inherited leaves a
/// mark.
fn answer_command(file: &Path) -> String {
    let file = file.display();
    format!(
        r#"${{AH_CANARY+mark canary}}; printf "%s|%s" "$AH_VALUE" "$PWD" > {file}.part && mv {file}.part {file}"#
    )
}

/// Keep only the basic variables, and one that no pane may have.
fn prepare_environment() {
    keep_only_basic_variables();
    set_canary();
}

/// Run `line` in bash with only the basic variables and `mark`.
fn run_in_bash(names: &OddNames, line: &str) {
    Command::new("bash")
        .args(["--noprofile", "--norc", "-c", line])
        .current_dir(names.path())
        .env_clear()
        .envs(basic_variables())
        .env("PATH", names.search_path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run bash");
}

/// The names do what the other tests rely on: put into a line without care,
/// each leaves its mark.
#[test]
#[serial_test::serial(env)]
fn each_name_runs_its_command_when_it_is_not_quoted() {
    let mut without = Vec::new();
    for (about, name) in ODD_NAMES {
        let names = OddNames::new();
        run_in_bash(&names, &format!("K={name}"));
        run_in_bash(&names, &format!(": '{name}'"));
        if names.marks().is_empty() {
            without.push(about);
        }
    }
    assert!(without.is_empty(), "no mark: {without:?}");
}

/// The line a backend runs in bash or, for Tilix, hands to it.
#[test]
#[serial_test::serial(env)]
fn values_reach_a_wrapped_command_unchanged() {
    let names = OddNames::new();
    unsafe { std::env::set_var("PATH", names.search_path()) };
    prepare_environment();
    let mut cases = Vec::new();
    for (index, (about, name)) in ODD_NAMES.into_iter().enumerate() {
        let answer = names.path().join(format!("answer-{index}"));
        let line = build_env_wrapped_command(&answer_command(&answer), Some(&[("AH_VALUE", name)]))
            .expect("a valid name");
        run_in_bash(&names, &line);
        // The line has ended: there is nothing to wait for.
        cases.push(Case {
            about: about.to_string(),
            answer,
            expected: format!("{name}|{}", names.path().display()),
        });
    }
    assert_all_arrive(&names, &cases, Duration::ZERO);
}

/// Texts with what kitty and GNU screen read as escapes in a line they type.
/// Most name the character `'`, which would end the quotes the text stands in.
const ESCAPED_TEXTS: [&str; 5] = [
    r"a\x27; mark hexadecimal; \x27",
    r"a\047; mark octal; \047",
    r"a\u0027; mark unicode; \u0027",
    r"a\\x27; mark doubled; \\x27",
    r"\n \t \e \r \\ $HOME ${HOME} ^A ^M",
];

/// `type_command` types a command line into a shell: each text, in single
/// quotes, reaches the command as it is.
fn assert_typed_as_given(names: &OddNames, about: &str, type_command: impl Fn(&str)) {
    let mut cases = Vec::new();
    for (index, text) in ESCAPED_TEXTS.into_iter().enumerate() {
        let answer = names.path().join(format!("{about}-{index}"));
        let command = format!(
            "printf '%s' '{text}' > {0}.part && mv {0}.part {0}",
            answer.display()
        );
        type_command(&command);
        cases.push(Case {
            about: format!("{about}, {text}"),
            answer,
            expected: text.to_string(),
        });
    }
    assert_all_arrive(names, &cases, TIMEOUT);
}

fn start_wezterm() -> WezTermMultiplexer {
    // `wezterm cli split-pane` gives a pane its own environment, not the
    // server's, so no program this process starts may have the canary.
    set_canary();
    keep_only_basic_variables();
    wezterm_server::start_private_wezterm()
        .unwrap_or_else(|err| panic!("a private wezterm-mux-server is required: {err}"));
    // For the same reason: not the user's shell setup.
    let runtime_dir = std::env::var_os("WEZTERM_TEST_RUNTIME_DIR").expect("the harness sets it");
    unsafe { std::env::set_var("HOME", Path::new(&runtime_dir).join("home")) };
    WezTermMultiplexer::new().expect("connect to the private mux server")
}

fn split_wezterm(
    mux: &WezTermMultiplexer,
    direction: SplitDirection,
    options: &CommandOptions,
    command: &str,
) {
    let viewer = std::env::var("WEZTERM_PANE").expect("the harness sets it");
    mux.split_pane(None, Some(&viewer), direction, None, options, Some(command))
        .expect("split");
}

#[test]
#[serial_test::serial(env)]
fn a_wezterm_split_runs_a_command_with_quotes_and_newlines() {
    let mux = start_wezterm();
    let dir = tempfile::tempdir().expect("tempdir");
    let answer = dir.path().join("answer");
    let script = r#"/bin/sh -c 'printf "%s\n" "$1" '\''two  words'\'' "it'\''s" > $OUT.part
mv $OUT.part $OUT' sh 'an argument'"#
        .replace("$OUT", &answer.display().to_string());
    split_wezterm(
        &mux,
        SplitDirection::Vertical,
        &CommandOptions::default(),
        &script,
    );
    assert_eq!(
        read_when_written(&answer, Instant::now() + TIMEOUT).as_deref(),
        Some("an argument\ntwo  words\nit's\n")
    );
}

#[test]
#[serial_test::serial(env)]
fn values_and_directories_reach_a_wezterm_split_unchanged() {
    let names = OddNames::new();
    unsafe { std::env::set_var("PATH", names.search_path()) };
    let mux = start_wezterm();
    let mut cases = Vec::new();
    for (index, (about, name)) in ODD_NAMES.into_iter().enumerate() {
        let directory = names.directory(name);
        let answer = names.path().join(format!("answer-{index}"));
        // Alternating, so that the first pane keeps room for each split.
        let direction = match index % 2 {
            0 => SplitDirection::Vertical,
            _ => SplitDirection::Horizontal,
        };
        split_wezterm(
            &mux,
            direction,
            &CommandOptions {
                cwd: Some(&directory),
                env: Some(&[("AH_VALUE", name)]),
            },
            &answer_command(&answer),
        );
        cases.push(Case {
            about: about.to_string(),
            answer,
            expected: format!("{name}|{}", directory.display()),
        });
    }
    assert_all_arrive(&names, &cases, TIMEOUT);
}

#[test]
#[serial_test::serial(env)]
fn values_and_directories_reach_a_kitty_pane_unchanged() {
    let names = OddNames::new();
    unsafe { std::env::set_var("PATH", names.search_path()) };
    prepare_environment();
    let kitty = kitty_server::Kitty::start();
    let mux = KittyMultiplexer::with_socket_path(kitty.socket.to_string_lossy().into_owned());
    let mut cases = Vec::new();
    for (index, (about, name)) in ODD_NAMES.into_iter().enumerate() {
        let directory = names.directory(name);
        let options = CommandOptions {
            cwd: Some(&directory),
            env: Some(&[("AH_VALUE", name)]),
        };
        let expected = format!("{name}|{}", directory.display());
        let direction = match index % 2 {
            0 => SplitDirection::Vertical,
            _ => SplitDirection::Horizontal,
        };

        let answer = names.path().join(format!("split-{index}"));
        mux.split_pane(
            None,
            None,
            direction,
            None,
            &options,
            Some(&answer_command(&answer)),
        )
        .expect("split");
        cases.push(Case {
            about: format!("{about}, in a split"),
            answer,
            expected: expected.clone(),
        });

        // A pane that runs a shell, with the variable set and in another
        // directory; the command is typed into it.
        let shell = mux
            .split_pane(
                None,
                None,
                direction,
                None,
                &CommandOptions {
                    cwd: Some(names.path()),
                    env: options.env,
                },
                None,
            )
            .expect("split");
        let answer = names.path().join(format!("typed-{index}"));
        mux.run_command(&shell, &answer_command(&answer), &options)
            .expect("type the command");
        cases.push(Case {
            about: format!("{about}, typed"),
            answer,
            expected,
        });
    }

    // kitty itself replaces variables in what it is given.
    for (index, value) in ["a $HOME b", "a ${HOME} b", "a $$ b", "$1 $"].into_iter().enumerate() {
        let answer = names.path().join(format!("variable-{index}"));
        mux.split_pane(
            None,
            None,
            SplitDirection::Horizontal,
            None,
            &CommandOptions {
                cwd: Some(names.path()),
                env: Some(&[("AH_VALUE", value)]),
            },
            Some(&answer_command(&answer)),
        )
        .expect("split");
        cases.push(Case {
            about: format!("a variable's name, {index}"),
            answer,
            expected: format!("{value}|{}", names.path().display()),
        });
    }
    assert_all_arrive(&names, &cases, TIMEOUT);
}

#[test]
#[serial_test::serial(env)]
fn a_command_typed_into_a_kitty_pane_arrives_as_given() {
    let names = OddNames::new();
    unsafe { std::env::set_var("PATH", names.search_path()) };
    prepare_environment();
    let kitty = kitty_server::Kitty::start();
    let mux = KittyMultiplexer::with_socket_path(kitty.socket.to_string_lossy().into_owned());
    let options = CommandOptions {
        cwd: Some(names.path()),
        ..CommandOptions::default()
    };
    let shell = mux
        .split_pane(None, None, SplitDirection::Vertical, None, &options, None)
        .expect("split");
    assert_typed_as_given(&names, "run", |command| {
        mux.run_command(&shell, command, &CommandOptions::default())
            .expect("type the command");
    });
}

/// A detached screen session in a `SCREENDIR` of its own; it ends with this
/// value.
struct Screen {
    session: String,
}

impl Screen {
    /// Start the session and make it this process's own, as if the test ran
    /// in one of its windows.
    fn start(names: &OddNames) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let sockets = names.directory("sockets");
        std::fs::set_permissions(&sockets, std::fs::Permissions::from_mode(0o700))
            .expect("make the socket directory private");
        prepare_environment();
        unsafe { std::env::set_var("SCREENDIR", &sockets) };
        let session = format!("ah-mux-quoting-{}", std::process::id());
        // The windows run a plain sh without anyone's shell setup.
        let started = screen_command()
            .args(["-d", "-m", "-S", &session, "/bin/sh"])
            .env_clear()
            .envs(basic_variables())
            .env("SCREENDIR", &sockets)
            .env("PATH", names.search_path())
            .env("HOME", names.home())
            .env("SHELL", "/bin/sh")
            .env("SCREENRC", "/dev/null")
            .env("SYSSCREENRC", "/dev/null")
            .reliable_output()
            .expect("screen is required: run this test in the development shell");
        assert!(started.status.success(), "screen: {}", started.status);
        let mut screen = Self { session };
        let deadline = Instant::now() + TIMEOUT;
        while !screen.command(&["-Q", "windows"]).status.success() {
            assert!(
                Instant::now() < deadline,
                "the screen session never answered"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        // In a window `$STY` is `<pid>.<name>`. Screen finds the session by it
        // only in that form when no `-S` names one.
        let listed = screen.command(&["-ls"]);
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
        screen.session = listed
            .split_whitespace()
            .find(|word| word.ends_with(&format!(".{}", screen.session)))
            .unwrap_or_else(|| panic!("the session is not listed: {listed}"))
            .to_string();
        unsafe { std::env::set_var("STY", &screen.session) };
        screen
    }

    fn command(&self, arguments: &[&str]) -> std::process::Output {
        let mut command: Command = screen_command();
        command.args(["-S", &self.session]).args(arguments);
        command.reliable_output().expect("run screen")
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.command(&["-X", "quit"]);
    }
}

#[test]
#[serial_test::serial(env)]
fn directories_reach_a_screen_window_and_split_unchanged() {
    let names = OddNames::new();
    let _screen = Screen::start(&names);
    let mux = ScreenMultiplexer::new().expect("screen");
    let mut cases = Vec::new();
    for (index, (about, name)) in ODD_NAMES.into_iter().enumerate() {
        let directory = names.directory(name);
        let expected = format!("|{}", directory.display());

        let answer = names.path().join(format!("split-{index}"));
        mux.split_pane(
            None,
            None,
            SplitDirection::Horizontal,
            None,
            &CommandOptions {
                cwd: Some(&directory),
                ..CommandOptions::default()
            },
            Some(&answer_command(&answer)),
        )
        .expect("split");
        cases.push(Case {
            about: format!("{about}, in a split"),
            answer,
            expected: expected.clone(),
        });

        let answer = names.path().join(format!("window-{index}"));
        mux.open_window(&WindowOptions {
            title: Some(&format!("window-{index}")),
            cwd: Some(&directory),
            init_command: Some(&answer_command(&answer)),
            ..WindowOptions::default()
        })
        .expect("open a window");
        cases.push(Case {
            about: format!("{about}, in a window"),
            answer,
            expected,
        });
    }
    assert_all_arrive(&names, &cases, TIMEOUT);
}

#[test]
#[serial_test::serial(env)]
fn a_command_typed_into_a_screen_window_arrives_as_given() {
    let names = OddNames::new();
    let _screen = Screen::start(&names);
    let mux = ScreenMultiplexer::new().expect("screen");
    // Screen types into the session's only window, whatever the id.
    assert_typed_as_given(&names, "run", |command| {
        mux.run_command(&"0".to_string(), command, &CommandOptions::default())
            .expect("type the command");
    });
    // Within a session this types the command into it.
    assert_typed_as_given(&names, "start", |command| {
        mux.start_session("unused", Some(command), &WindowOptions::default())
            .expect("type the command");
    });
}

/// Screen reads `$`, `^` and backslashes in what it is told to type, and the
/// shell reads the quotes: both leave the command as it was given.
#[test]
#[serial_test::serial(env)]
fn a_screen_split_runs_its_command_as_given() {
    let names = OddNames::new();
    let _screen = Screen::start(&names);
    let answer = names.path().join("answer");
    let text = r#"it'\''s "$HOME" ^A \n \\ `not-a-command`"#;
    ScreenMultiplexer::new()
        .expect("screen")
        .split_pane(
            None,
            None,
            SplitDirection::Horizontal,
            None,
            &CommandOptions::default(),
            Some(&format!(
                "AH_VALUE=set; printf '%s|%s' '{text}' \"$AH_VALUE\" > {0}.part && mv {0}.part {0}",
                answer.display()
            )),
        )
        .expect("split");
    assert_eq!(
        read_when_written(&answer, Instant::now() + TIMEOUT).as_deref(),
        Some(r#"it's "$HOME" ^A \n \\ `not-a-command`|set"#)
    );
}
