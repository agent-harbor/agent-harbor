// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Variables too large for tmux's own arguments reach a pane through a
//! launcher script. It holds their values, so only the user can read it, and
//! it is gone before the pane's command runs, or when tmux starts no pane. The
//! variables win over the user's profile, the shell's arguments do not show
//! their values, and no profile can keep the files.
//!
//! The tmux server is a private one: its socket is in a directory of the
//! test's own, and so are the profiles. A missing tmux or bash fails the
//! tests; a missing zsh or fish is recorded as a skipped test.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_mux::TmuxMultiplexer;
use ah_mux_core::{CommandOptions, Multiplexer, MuxError, SplitDirection, WindowOptions};

#[path = "common/basic_environment.rs"]
mod basic_environment;

/// Generous, for a loaded host: only a command that never runs uses it up.
const TIMEOUT: Duration = Duration::from_secs(60);
const SESSION: &str = "launcher";
const SOCKET: &str = "ah-test-launcher";
const VALUE: &str = "it's a dummy value";

/// What a test starts panes with.
struct Fixture {
    root: tempfile::TempDir,
    search_path: Option<OsString>,
    long: String,
}

impl Fixture {
    fn new() -> Self {
        // Short, for tmux's socket path.
        let root = tempfile::Builder::new().prefix("ahl").tempdir_in("/tmp").expect("tempdir");
        for name in ["bin", "home", "launch", "sockets"] {
            std::fs::create_dir(root.path().join(name)).expect("create a directory");
        }
        let fixture = Self {
            root,
            search_path: std::env::var_os("PATH"),
            long: "x".repeat(4096),
        };
        // Answers with its argument, the variable, what it should not have
        // inherited, and what is left where the launcher scripts are written.
        fixture.write_program(
            "observe",
            r#"#!/bin/sh
{ echo "argument: $1"; echo "value: $AH_VALUE${AH_CANARY+ canary}"; ls -A "$AH_LAUNCH"; } > "$AH_ANSWER.part"
mv "$AH_ANSWER.part" "$AH_ANSWER"
exec sleep 300
"#,
        );
        // Stands in for the user's shell.
        fixture.write_program(
            "shell",
            r#"#!/bin/sh
if [ "$1" = -lc ]; then exec /bin/sh -c "$2"; fi
exec "$(dirname "$0")/observe" none
"#,
        );
        // The server gets its environment from the first client, which is one
        // of the backend's.
        basic_environment::set_canary();
        basic_environment::keep_only_basic_variables();
        for (name, value) in [
            ("HOME", fixture.path("home")),
            ("XDG_CONFIG_HOME", fixture.path("home/.config")),
            ("XDG_DATA_HOME", fixture.path("home/.local/share")),
            ("TMPDIR", fixture.path("launch")),
            ("TMUX_TMPDIR", fixture.path("sockets")),
            ("TMUX_TEST_SOCKET", SOCKET.into()),
            ("SHELL", "/bin/sh".into()),
        ] {
            unsafe { std::env::set_var(name, value) };
        }
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn write_program(&self, name: &str, text: &str) {
        ah_test_process_tree::write_executable(self.path("bin").join(name), text)
            .expect("write a program");
    }

    /// The launcher scripts, and their directories, that are still there.
    fn left(&self) -> Vec<String> {
        std::fs::read_dir(self.path("launch"))
            .expect("list the directory")
            .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Start a pane in one of the ways the backend has, with an environment
    /// that needs a launcher script. Its command answers in `answer`.
    fn launch(&self, way: Way, answer: &Path) -> Result<(), MuxError> {
        let launch = self.path("launch").to_string_lossy().into_owned();
        let shell = self.path("bin/shell").to_string_lossy().into_owned();
        let answer = answer.to_string_lossy().into_owned();
        let env = [
            ("AH_VALUE", VALUE),
            ("AH_LONG", self.long.as_str()),
            ("AH_LAUNCH", launch.as_str()),
            ("AH_ANSWER", answer.as_str()),
            ("SHELL", shell.as_str()),
        ];
        let command = format!("{} given", self.path("bin/observe").display());
        let window = |init_command| WindowOptions {
            title: Some("launched"),
            init_command,
            env: Some(&env),
            ..Default::default()
        };
        let options = CommandOptions {
            env: Some(&env),
            ..Default::default()
        };
        // The active pane of the session's window.
        let pane = format!("{SESSION}:");
        let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
        let split = |command| {
            mux.split_pane(
                None,
                Some(&pane),
                SplitDirection::Vertical,
                None,
                &options,
                command,
            )
        };
        match way {
            Way::Session => mux.start_session(SESSION, None, &window(None)),
            Way::Window => mux.open_window(&window(None)).map(drop),
            Way::WindowCommand => mux.open_window(&window(Some(&command))).map(drop),
            Way::Split => split(None).map(drop),
            Way::SplitCommand => split(Some(&command)).map(drop),
            Way::Respawn => mux.respawn_pane(&pane, &command, &options),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(path) = &self.search_path {
            unsafe { std::env::set_var("PATH", path) };
        }
        // `TMUX_TMPDIR` still names this fixture's directory, so this reaches
        // no other server.
        let tmux = |command: &str| {
            Command::new("tmux")
                .env("TMUX_TMPDIR", self.path("sockets"))
                .args(["-L", SOCKET, command])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        tmux("kill-server");
        let deadline = Instant::now() + Duration::from_secs(5);
        while tmux("list-sessions") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Session,
    Window,
    WindowCommand,
    Split,
    SplitCommand,
    Respawn,
}

/// In an order that works on a real server: the session is there first.
const WAYS: [Way; 6] = [
    Way::Session,
    Way::Window,
    Way::WindowCommand,
    Way::Split,
    Way::SplitCommand,
    Way::Respawn,
];

/// Poll until `done`, at most for [`TIMEOUT`].
fn wait_until(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[test]
#[serial_test::serial(env)]
fn the_launcher_script_is_gone_before_the_panes_command_runs() {
    let fixture = Fixture::new();
    let mut report = String::new();
    for way in WAYS {
        let answer = fixture.path(&format!("answer-{way:?}"));
        fixture
            .launch(way, &answer)
            .unwrap_or_else(|err| panic!("{way:?}: a real tmux is required: {err}"));
        // One at a time, so that no other script is there meanwhile.
        let answered = wait_until(|| answer.exists());
        let argument = match way {
            Way::Session | Way::Window | Way::Split => "none",
            Way::WindowCommand | Way::SplitCommand | Way::Respawn => "given",
        };
        let expected = format!("argument: {argument}\nvalue: {VALUE}\n");
        let got = std::fs::read_to_string(&answer).unwrap_or_default();
        if !answered || got != expected {
            report.push_str(&format!("{way:?}: expected {expected:?}, got {got:?}\n"));
        }
    }
    assert!(report.is_empty(), "{report}");
    assert!(fixture.left().is_empty(), "{:?}", fixture.left());
}

/// tmux refuses to split a pane that is too small.
#[test]
#[serial_test::serial(env)]
fn no_launcher_script_stays_when_tmux_has_no_space_for_a_pane() {
    let fixture = Fixture::new();
    let answer = fixture.path("answer");
    fixture.launch(Way::Session, &answer).expect("a real tmux is required");
    let refusal = (0..20)
        .find_map(|_| fixture.launch(Way::SplitCommand, &answer).err())
        .expect("a pane cannot be split without end");
    assert!(refusal.to_string().contains("no space for"), "{refusal}");
    // The panes that did start remove theirs.
    assert!(
        wait_until(|| fixture.left().is_empty()),
        "{:?}",
        fixture.left()
    );
}

#[test]
#[serial_test::serial(env)]
fn the_launcher_script_is_private_and_removed_when_tmux_starts_no_pane() {
    let fixture = Fixture::new();
    // Refuses every pane. Notes how many lines of the script hold the value,
    // and the modes of its directory and of all files there.
    fixture.write_program(
        "tmux",
        r#"#!/bin/sh
if [ "$1" = -L ]; then shift 2; fi
case "$1" in
has-session) [ ! -e "$AH_NO_SESSION" ] ;;
new-session | new-window | split-window | respawn-pane)
  for last; do :; done
  eval "set -- $last"
  {
    grep -c 'dummy value' "$2"
    ls -ld "$(dirname "$2")" | cut -c1-10
    ls -l "$(dirname "$2")" | sed 1d | cut -c1-10
  } > "$AH_SEEN"
  echo "create pane failed" >&2
  exit 1
  ;;
esac
"#,
    );
    let search_path = format!(
        "{}:{}",
        fixture.path("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let (seen, no_session) = (fixture.path("seen"), fixture.path("no-session"));
    for (name, value) in [
        ("PATH", OsString::from(search_path)),
        ("AH_SEEN", seen.clone().into()),
        ("AH_NO_SESSION", no_session.clone().into()),
    ] {
        unsafe { std::env::set_var(name, value) };
    }

    let mut report = String::new();
    for way in WAYS {
        if way == Way::Session {
            std::fs::write(&no_session, "").expect("write a file");
        } else {
            let _ = std::fs::remove_file(&no_session);
        }
        let _ = std::fs::remove_file(&seen);
        let result = fixture.launch(way, &fixture.path("answer"));
        assert!(result.is_err(), "{way:?}: tmux started no pane");
        let seen = std::fs::read_to_string(&seen).unwrap_or_default();
        let mut expected = "1\ndrwx------\n-rw-------\n".to_string();
        if [Way::WindowCommand, Way::SplitCommand, Way::Respawn].contains(&way) {
            // The file the command's shell reads.
            expected.push_str("-rw-------\n");
        }
        if seen != expected || !fixture.left().is_empty() {
            report.push_str(&format!(
                "{way:?}: tmux saw {seen:?}, left {:?}\n",
                fixture.left()
            ));
        }
    }
    assert!(report.is_empty(), "{report}");
}

/// Values that a shell changes if they are quoted for another one.
const VALUES: [(&str, &str); 5] = [
    ("AH_SPACES", "two  words "),
    ("AH_QUOTES", r#"it's "quoted""#),
    ("AH_BACKSLASHES", r"a\b \\c \' \n \"),
    ("AH_NEWLINE", "one\ntwo"),
    (
        "AH_SUBSTITUTIONS",
        "$HOME `not-a-command` $(not-a-command) (x) * ~",
    ),
];

/// A command in the user's `shell`, whose `profile` replaces the variables and
/// adds one of its own, gets the variables it was given.
fn check_a_login_shell(shell: &str, profile: &str) {
    let fixture = Fixture::new();
    let program = which::which(shell)
        .unwrap_or_else(|err| panic!("{shell} is required (development shell): {err}"));
    // The shell, by its own name, after noting its arguments.
    let arguments = fixture.path("arguments");
    std::fs::create_dir(fixture.path("shells")).expect("create a directory");
    let noting = fixture.path("shells").join(shell);
    ah_test_process_tree::write_executable(
        &noting,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\nexec '{}' \"$@\"\n",
            arguments.display(),
            program.display()
        ),
    )
    .expect("write a program");
    fixture.write_program(
        "values",
        r#"#!/bin/sh
{
  printf '%s\0' "$AH_SPACES" "$AH_QUOTES" "$AH_BACKSLASHES" "$AH_NEWLINE" "$AH_SUBSTITUTIONS"
  printf '%s\0' "$PATH" "$AH_PROFILE" "$(ls -A "$AH_LAUNCH")"
} > "$AH_ANSWER.part"
mv "$AH_ANSWER.part" "$AH_ANSWER"
"#,
    );

    let export = |name: &str, value: &str| match shell {
        "fish" => format!("set -gx {name} {value}\n"),
        _ => format!("export {name}={value}\n"),
    };
    let mut text = export("AH_PROFILE", "ran");
    for (name, _) in VALUES {
        text.push_str(&export(name, "from-the-profile"));
    }
    text.push_str(match shell {
        "fish" => "set -gx PATH /from/the/profile $PATH\n",
        _ => "export PATH=/from/the/profile:$PATH\n",
    });
    let profile = fixture.path("home").join(profile);
    std::fs::create_dir_all(profile.parent().expect("a parent")).expect("create a directory");
    std::fs::write(profile, text).expect("write the profile");

    let answer = fixture.path("answer");
    let search_path = std::env::var("PATH").expect("PATH");
    let (launch, home) = (fixture.path("launch"), fixture.path("home"));
    let mut env = VALUES.to_vec();
    for (name, value) in [
        ("AH_LONG", Path::new(&fixture.long)),
        ("AH_LAUNCH", launch.as_path()),
        ("AH_ANSWER", answer.as_path()),
        ("HOME", home.as_path()),
        ("PATH", Path::new(&search_path)),
        ("SHELL", noting.as_path()),
    ] {
        env.push((name, value.to_str().expect("UTF-8")));
    }
    let command = fixture.path("bin/values").display().to_string();
    let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
    mux.open_window(&WindowOptions {
        title: Some("login-shell"),
        init_command: Some(&command),
        env: Some(&env),
        ..Default::default()
    })
    .expect("a real tmux is required");
    assert!(wait_until(|| answer.exists()), "{shell} ran no command");

    let got = std::fs::read_to_string(&answer).expect("read the answer");
    let got: Vec<&str> = got.split_terminator('\0').collect();
    let mut expected: Vec<&str> = VALUES.iter().map(|(_, value)| *value).collect();
    // Its profile did run, and nothing is left of the launcher.
    expected.extend([search_path.as_str(), "ran", ""]);
    assert_eq!(got, expected, "{shell}");
    let arguments = std::fs::read_to_string(&arguments).expect("read the arguments");
    assert!(
        arguments.contains(&command),
        "{shell} did not get the command"
    );
    let shown: Vec<&str> = VALUES
        .iter()
        .filter(|(name, value)| arguments.contains(name) || arguments.contains(value))
        .map(|(name, _)| *name)
        .collect();
    assert!(shown.is_empty(), "{shell}'s arguments show {shown:?}");
}

#[test]
#[serial_test::serial(env)]
fn the_variables_win_over_the_profile_of_bash_and_are_not_in_its_arguments() {
    check_a_login_shell("bash", ".bash_profile");
}

#[test]
#[serial_test::serial(env)]
fn the_variables_win_over_the_profile_of_zsh_and_are_not_in_its_arguments() {
    if which::which("zsh").is_err() {
        ci_skip_tracker::skip_void!("zsh is not on PATH");
    }
    check_a_login_shell("zsh", ".zprofile");
}

#[test]
#[serial_test::serial(env)]
fn the_variables_win_over_the_profile_of_fish_and_are_not_in_its_arguments() {
    if which::which("fish").is_err() {
        ci_skip_tracker::skip_void!("fish is not on PATH");
    }
    check_a_login_shell("fish", ".config/fish/config.fish");
}

/// Profiles that would keep a file which the login shell has to remove.
fn check_nothing_is_left(shell: &str, profile: &str) {
    let program = which::which(shell)
        .unwrap_or_else(|err| panic!("{shell} is required (development shell): {err}"));
    let replaced = match shell {
        "fish" => [
            "function rm; end\nfunction rmdir; end\n",
            "alias rm true\nalias rmdir true\n",
        ],
        "bash" => [
            "rm() { :; }\nrmdir() { :; }\n",
            "shopt -s expand_aliases\nalias rm=: rmdir=:\n",
        ],
        _ => ["rm() { :; }\nrmdir() { :; }\n", "alias rm=: rmdir=:\n"],
    };
    let mut report = String::new();
    for (about, text) in [
        ("rm is a function", replaced[0]),
        ("rm is an alias", replaced[1]),
        ("exits", "exit 3\n"),
    ] {
        let fixture = Fixture::new();
        let (answer, ran) = (fixture.path("answer"), fixture.path("profile-ran"));
        let profile = fixture.path("home").join(profile);
        std::fs::create_dir_all(profile.parent().expect("a parent")).expect("create a directory");
        std::fs::write(profile, format!(": > '{}'\n{text}", ran.display()))
            .expect("write the profile");
        let (launch, home) = (fixture.path("launch"), fixture.path("home"));
        let search_path = std::env::var("PATH").expect("PATH");
        let env = [
            ("AH_VALUE", Path::new(VALUE)),
            ("AH_LONG", Path::new(&fixture.long)),
            ("AH_LAUNCH", launch.as_path()),
            ("AH_ANSWER", answer.as_path()),
            ("HOME", home.as_path()),
            ("PATH", Path::new(&search_path)),
            ("SHELL", program.as_path()),
        ]
        .map(|(name, value)| (name, value.to_str().expect("UTF-8")));
        let command = format!("{} given", fixture.path("bin/observe").display());
        TmuxMultiplexer::with_session_name(SESSION.to_string())
            .open_window(&WindowOptions {
                title: Some("profile"),
                init_command: Some(&command),
                env: Some(&env),
                ..Default::default()
            })
            .expect("a real tmux is required");

        // The command need not run when the profile exits.
        let awaited = if about == "exits" { &ran } else { &answer };
        if !wait_until(|| awaited.exists()) {
            report.push_str(&format!("{about}: {} never came\n", awaited.display()));
        }
        if !fixture.left().is_empty() {
            report.push_str(&format!("{about}: left {:?}\n", fixture.left()));
        }
    }
    assert!(report.is_empty(), "{shell}:\n{report}");
}

#[test]
#[serial_test::serial(env)]
fn no_launcher_file_stays_with_any_profile_of_bash() {
    check_nothing_is_left("bash", ".bash_profile");
}

#[test]
#[serial_test::serial(env)]
fn no_launcher_file_stays_with_any_profile_of_zsh() {
    if which::which("zsh").is_err() {
        ci_skip_tracker::skip_void!("zsh is not on PATH");
    }
    check_nothing_is_left("zsh", ".zprofile");
}

#[test]
#[serial_test::serial(env)]
fn no_launcher_file_stays_with_any_profile_of_fish() {
    if which::which("fish").is_err() {
        ci_skip_tracker::skip_void!("fish is not on PATH");
    }
    check_nothing_is_left("fish", ".config/fish/config.fish");
}
