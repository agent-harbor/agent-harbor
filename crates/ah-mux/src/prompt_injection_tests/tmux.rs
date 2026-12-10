// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A task prompt reaches the agent byte for byte through tmux, and nothing a
//! caller passes to the backend as data runs as a command (see
//! `crate::prompt_injection_fixture`).
//!
//! tmux takes a pane's command as the last words of `split-window`,
//! `new-window` or `respawn-pane`: one word is run by the server's
//! `default-shell` as `<shell> -c <word>`, several are run as an argv with no
//! shell, and `-e NAME=VALUE` sets a variable of the pane without parsing it
//! (tmux(1), <https://man.openbsd.org/tmux.1>; tmux `spawn.c`,
//! `spawn_pane`). tmux expands formats in neither the command nor an `-e`
//! value (checked with tmux 3.4). The tests with a stand-in `tmux` turn the
//! call the backend made into the process tmux would start ([`tmux_pane`])
//! and run only that.
//!
//! Two inputs meet a shell or a tmux format on the way, and have a test each.
//! A pane's environment is written into its private launcher script
//! (`crate::pane_env`) as `export NAME=<value>` lines, where a name cannot be
//! quoted; no value goes on a tmux command line, which every local user can
//! read. And tmux expands formats in a start directory (`-c`), where `#(…)`
//! runs a command in the tmux server, which the last test shows with a real
//! tmux.
//!
//! The stand-in `tmux` is a shell script and the panes run `/bin/sh`, so
//! the tests need a POSIX host.
#![cfg(unix)]

use super::*;
use crate::prompt_injection_fixture::InjectionFixture;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The session the backend under test addresses.
const SESSION: &str = "ah-injection";

/// The stand-in `tmux`: it prints what tmux prints for the calls whose output
/// the backend reads (the new pane's id for `split-window -P`, and
/// `session:window.pane` for `new-window -P`) and accepts every other call,
/// so the session and the panes the backend checks for exist.
const FAKE_TMUX: &str = "for word in \"$@\"; do\n\
                         case \"$word\" in\n\
                         split-window) echo '%1'; exit 0 ;;\n\
                         new-window) echo 'ah-injection:1.0'; exit 0 ;;\n\
                         esac\n\
                         done\n\
                         exit 0";

/// The process tmux would start for the pane of the one recorded call of
/// `subcommand` (`split-window`, `new-window` or `respawn-pane`), and the
/// variables the call's `-e` options set for the pane.
///
/// tmux reads the call's options with getopt: `-c`, `-e`, `-F`, `-l`, `-n`,
/// `-p` and `-t` take a value, the other letters it accepts there are flags,
/// and the first other word starts the shell-command. A shell-command of one
/// word is run by the server's `default-shell` as `<shell> -c <word>`
/// (`/bin/sh` here); one of several words is run as that argv, with no
/// shell (tmux(1), "split-window", "new-window"; tmux `spawn.c`).
fn tmux_pane(
    fixture: &InjectionFixture,
    label: &str,
    subcommand: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let calls = fixture.cli_calls();
    let mut matching = calls.iter().filter(|call| call.iter().any(|word| word == subcommand));
    let call = matching.next().unwrap_or_else(|| {
        panic!(
            "{label}: no `tmux {subcommand}` call; {}",
            fixture.log_status()
        )
    });
    assert!(
        matching.next().is_none(),
        "{label}: more than one `tmux {subcommand}` call; {}",
        fixture.log_status()
    );
    let start = call.iter().position(|word| word == subcommand).map_or(0, |index| index + 1);
    let mut words = call[start..].iter();
    let mut call_env = Vec::new();
    let mut command = Vec::new();
    while let Some(word) = words.next() {
        match word.as_str() {
            "-c" | "-F" | "-l" | "-n" | "-p" | "-t" => {
                words.next();
            }
            "-e" => {
                let assignment = words.next().unwrap_or_else(|| {
                    panic!("{label}: `-e` without a value; {}", fixture.log_status())
                });
                let (name, value) = assignment.split_once('=').unwrap_or_else(|| {
                    panic!(
                        "{label}: `-e {assignment}` sets no value; {}",
                        fixture.log_status()
                    )
                });
                call_env.push((name.to_string(), value.to_string()));
            }
            "-a" | "-b" | "-d" | "-f" | "-h" | "-I" | "-k" | "-P" | "-S" | "-v" | "-Z" => {}
            "--" => command.extend(words.by_ref().cloned()),
            option if option.starts_with('-') => panic!(
                "{label}: the model of tmux does not know the option {option:?}; {}",
                fixture.log_status()
            ),
            _ => {
                command.push(word.clone());
                command.extend(words.by_ref().cloned());
            }
        }
    }
    let argv = match command.len() {
        0 => panic!(
            "{label}: the `tmux {subcommand}` call names no command; {}",
            fixture.log_status()
        ),
        1 => vec!["/bin/sh".to_string(), "-c".to_string(), command.remove(0)],
        _ => command,
    };
    fixture.write_log(
        &format!("{label}: tmux pane"),
        &format!("argv={argv:#?}\nenv={call_env:#?}\n"),
    );
    (argv, call_env)
}

/// The environment of a pane: what the tmux server gives every pane, then
/// the call's own `-e` variables, which win. Here the server's environment is
/// the test's `PATH`, which starts with the stand-in `tmux` (so a pane that
/// runs `tmux set-option …` reaches the stand-in, never a real server), and
/// a `HOME` of the fixture's own (so a login shell reads no profile of the
/// host).
fn pane_environment(
    fixture: &InjectionFixture,
    call_env: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "PATH".to_string(),
            std::env::var("PATH").expect("PATH is set"),
        ),
        ("HOME".to_string(), fixture.dir().display().to_string()),
    ];
    env.extend(call_env);
    env
}

/// Give the test a temporary directory of its own: `TMPDIR` becomes a fresh
/// 0700 directory in the fixture, so the pane launchers the backend writes
/// are the only entries there, and no other test or process adds one. The
/// fixture's environment snapshot (`_env`) restores `TMPDIR`.
fn use_private_tmpdir(fixture: &InjectionFixture) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = fixture.dir().join("tmp");
    std::fs::create_dir_all(&tmp).expect("create the test's TMPDIR");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700))
        .expect("make the test's TMPDIR private");
    std::env::set_var("TMPDIR", &tmp);
}

/// The pane launchers in the temporary directory: each is a private
/// directory `ah-mux-env.<random>` holding the script (`crate::pane_env`).
fn launcher_scripts() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(crate::pane_env::LAUNCHER_DIR_PREFIX))
        })
        .collect()
}

/// The launchers written since `before` (an earlier [`launcher_scripts`]).
/// A launcher removes itself when the pane runs it; one that no pane ran is
/// removed with the fixture.
fn launcher_scripts_since(before: &[PathBuf]) -> Vec<PathBuf> {
    launcher_scripts()
        .into_iter()
        .filter(|script| !before.contains(script))
        .collect()
}

/// Assert that the pane's environment value is on no tmux command line: in
/// no `-e` option of the pane's call (`call_env`) and in no word of any
/// recorded call. Every local user can read a command line
/// (`/proc/<pid>/cmdline`); the value travels in the pane's launcher.
fn assert_value_on_no_command_line(
    fixture: &InjectionFixture,
    label: &str,
    call_env: &[(String, String)],
) {
    assert!(
        call_env.is_empty(),
        "{label}: the pane environment must not go through `-e`, got {call_env:?}; {}",
        fixture.log_status()
    );
    let value = fixture.env_value();
    assert!(
        !fixture.cli_calls().iter().flatten().any(|word| word.contains(value)),
        "{label}: the environment value is on a tmux command line, where every local user \
         can read it; {}",
        fixture.log_status()
    );
}

/// Assert that no launcher is left: the pane removed its own when it ran it.
fn assert_no_launcher_left(fixture: &InjectionFixture, label: &str) {
    let left = launcher_scripts();
    assert!(
        left.is_empty(),
        "{label}: a launcher was left behind after its pane ran: {left:?}; {}",
        fixture.log_status()
    );
}

/// A file under `/tmp` that only a command smuggled in by the test creates:
/// its name is unique to the run, and it is removed before the test and when
/// the guard is dropped, however the test ends.
struct InjectedFile {
    path: PathBuf,
}

impl InjectedFile {
    fn new(what: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before the unix epoch")
            .as_nanos();
        let path = PathBuf::from(format!(
            "/tmp/PWNED_tmux_{what}_{}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        Self { path }
    }

    fn exists(&self) -> bool {
        self.path.exists()
    }
}

impl Drop for InjectedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Split a pane with the agent's command line for each hostile prompt and a
/// hostile environment value small enough for `-e`, then run the process
/// tmux would start for it. The agent must get the prompt as its one
/// argument and the value unchanged, and nothing in them may run.
///
/// Green before the fix as well: the backend hands tmux the caller's command
/// line as one shell-command word, which the pane's shell parses once. The
/// value used to reach tmux as one `-e NAME=VALUE` word, which no shell
/// parses but every local user can read on the tmux command line; it now
/// reaches the pane through its launcher, so no tmux call names it, and the
/// launcher is gone once the pane ran it.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_tmux_split_pane() {
    let fixture = InjectionFixture::new("tmux");
    let _env = fixture.install_fake_cli("tmux", FAKE_TMUX);
    use_private_tmpdir(&fixture);
    let _socket = test_socket::Scope::enter(test_socket::unique());
    let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
    let env = fixture.pane_env();
    assert!(
        tmux_env_fits_inline(&env),
        "the environment must be one tmux used to take inline (`-e`); {}",
        fixture.log_status()
    );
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
        assert_eq!(pane, "%1", "{label}: {}", fixture.log_status());
        let (argv, call_env) = tmux_pane(&fixture, label, "split-window");
        assert_value_on_no_command_line(&fixture, label, &call_env);
        fixture.run_pane(label, &argv, &pane_environment(&fixture, call_env));
        fixture.assert_agent_got(label, prompt, true, None);
        assert_no_launcher_left(&fixture, label);
    });
}

/// The same with an environment too large for `-e`, whose launcher runs the
/// command as it always did: the pane runs `sh <script>`, which exports the
/// variables and runs the command line as
/// `<shell> -lc '<exports><command line>'`. The agent must get each prompt
/// and the value unchanged.
///
/// Green before the fix as well: the script quoted each value and the whole
/// `-lc` string once, as `shell_quote` does now.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_the_tmux_env_launcher_script() {
    let fixture = InjectionFixture::new("tmux-launcher");
    let _env = fixture.install_fake_cli("tmux", FAKE_TMUX);
    use_private_tmpdir(&fixture);
    let _socket = test_socket::Scope::enter(test_socket::unique());
    let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
    let filler = "x".repeat(TMUX_ENV_INLINE_LIMIT);
    let mut env = fixture.pane_env();
    env.push(("AH_MUX_INJECTION_FILLER", filler.as_str()));
    env.push(("SHELL", "/bin/sh"));
    assert!(
        !tmux_env_fits_inline(&env),
        "the environment must take the launcher script path; {}",
        fixture.log_status()
    );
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
        assert_eq!(pane, "%1", "{label}: {}", fixture.log_status());
        let (argv, call_env) = tmux_pane(&fixture, label, "split-window");
        assert_value_on_no_command_line(&fixture, label, &call_env);
        fixture.run_pane(label, &argv, &pane_environment(&fixture, call_env));
        fixture.assert_agent_got(label, prompt, true, None);
        assert_no_launcher_left(&fixture, label);
    });
}

/// Run `start`, a backend call that starts a pane with an environment too
/// large for `-e` holding a hostile variable name, and assert that the call
/// was refused with a configuration error before a launcher script was
/// written or tmux was asked for the pane (`subcommand`). When the call was
/// not refused, the pane is first run as tmux would run it, so a failure
/// also shows what the name did there.
fn assert_refused(
    fixture: &InjectionFixture,
    injected: &InjectedFile,
    label: &str,
    subcommand: &str,
    start: impl FnOnce() -> Result<(), MuxError>,
) {
    fixture.reset_records();
    let scripts_before = launcher_scripts();
    let result = start();
    let written = launcher_scripts_since(&scripts_before);
    fixture.write_log(
        &format!("{label}: result"),
        &format!("{result:?}\nlauncher scripts written: {written:?}\n"),
    );
    if result.is_ok() {
        let (argv, call_env) = tmux_pane(fixture, label, subcommand);
        fixture.run_pane(label, &argv, &pane_environment(fixture, call_env));
    }
    assert!(
        !injected.exists(),
        "{label}: a hostile environment variable name ran a command in the pane's shell, \
         creating {}; {}",
        injected.path.display(),
        fixture.log_status()
    );
    assert!(
        matches!(&result, Err(MuxError::ConfigurationError(_))),
        "{label}: a name that is not a shell variable name must be refused with a \
         configuration error, got {result:?}; {}",
        fixture.log_status()
    );
    assert!(
        written.is_empty(),
        "{label}: no launcher script may be written for a refused name, got {written:?}; {}",
        fixture.log_status()
    );
    assert!(
        !fixture
            .cli_calls()
            .iter()
            .any(|call| call.iter().any(|word| word == subcommand)),
        "{label}: tmux must not be asked for the pane (`{subcommand}`) once the name is \
         refused; {}",
        fixture.log_status()
    );
}

/// A pane's environment is written into a launcher script as
/// `export NAME=<quoted value>` lines, where a name cannot be quoted. A name
/// that is not a shell variable name must be refused, by every call that
/// writes such a script, before it writes one or asks tmux for the pane.
/// (The environment here is one too large for `-e`, the path that wrote a
/// launcher before every environment took one.)
///
/// Red before the fix: the name went into the script as it was, and the
/// pane's shell ran the `touch` it held.
#[test]
#[serial_test::serial(env)]
fn a_hostile_env_name_is_refused_before_a_tmux_env_launcher_script_is_written() {
    let fixture = InjectionFixture::new("tmux-env-name");
    let _env = fixture.install_fake_cli("tmux", FAKE_TMUX);
    use_private_tmpdir(&fixture);
    let _socket = test_socket::Scope::enter(test_socket::unique());
    let mux = TmuxMultiplexer::with_existing_session(SESSION.to_string());
    let injected = InjectedFile::new("env_name");
    let hostile_name = format!("AH_X;touch {};AH_Y", injected.path.display());
    let filler = "x".repeat(TMUX_ENV_INLINE_LIMIT);
    let env = [
        ("AH_MUX_INJECTION_FILLER", filler.as_str()),
        (hostile_name.as_str(), "value"),
        ("SHELL", "/bin/sh"),
    ];
    assert!(
        !tmux_env_fits_inline(&env),
        "the environment must take the launcher script path; {}",
        fixture.log_status()
    );
    let command = fixture.agent_command(&fixture.prompts()[0]);
    let command_opts = CommandOptions {
        cwd: None,
        env: Some(&env),
    };
    let window_opts = WindowOptions {
        title: None,
        cwd: None,
        profile: None,
        init_command: Some(&command),
        focus: false,
        env: Some(&env),
    };
    let pane: PaneId = "%1".to_string();

    assert_refused(&fixture, &injected, "split_pane", "split-window", || {
        mux.split_pane(
            None,
            None,
            SplitDirection::Vertical,
            None,
            &command_opts,
            Some(&command),
        )
        .map(|_pane| ())
    });
    assert_refused(&fixture, &injected, "open_window", "new-window", || {
        mux.open_window(&window_opts).map(|_window| ())
    });
    assert_refused(&fixture, &injected, "respawn_pane", "respawn-pane", || {
        mux.respawn_pane(&pane, &command, &command_opts)
    });
}

/// The test's own tmux server, stopped when the guard is dropped, however the
/// test ends: `kill-server` on the test's socket, then a wait until the
/// server no longer answers, so no server outlives the test.
struct OwnTmuxServer {
    socket: String,
}

impl OwnTmuxServer {
    /// Whether `tmux -L <socket> <args…>` succeeded within five seconds.
    fn run(&self, args: &[&str]) -> bool {
        let mut command = new_tmux_command();
        command.arg("-L").arg(&self.socket).args(args);
        crate::utils::command_output_with_timeout(command, None, Duration::from_secs(5))
            .is_ok_and(|output| output.status.success())
    }
}

impl Drop for OwnTmuxServer {
    fn drop(&mut self) {
        self.run(&["kill-server"]);
        eventually(Duration::from_secs(5), || !self.run(&["has-session"]));
    }
}

/// Whether `done` holds within `limit`, checked every 50 ms.
fn eventually(limit: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A start directory reaches tmux as data. tmux expands formats in `-c`
/// (tmux(1), "FORMATS"), where `#(…)` runs a shell command in the tmux
/// server; with every `#` doubled, a directory with a `#(touch …)` in its
/// name runs nothing, and the pane starts in exactly that directory.
///
/// Red before the fix: the directory went to `new-window -c` as it was, so
/// the server ran the `touch`, and the pane started elsewhere.
///
/// Runs a real tmux on a socket of its own; skipped where tmux is not
/// installed.
#[test]
#[serial_test::parallel(env)]
fn a_hash_paren_in_a_tmux_start_directory_runs_nothing_in_the_tmux_server() {
    let fixture = InjectionFixture::new("tmux-cwd");
    let socket = test_socket::unique();
    let _scope = test_socket::Scope::enter(socket.clone());
    let _server = OwnTmuxServer { socket };
    let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
    if !mux.is_available() {
        fixture.write_log("skipped", "tmux is not installed\n");
        return;
    }
    let injected = InjectedFile::new("cwd");
    // The `#(…)` holds a path, so the directory is several levels deep.
    let start_dir = fixture.dir().join(format!("start #(touch {})", injected.path.display()));
    std::fs::create_dir_all(&start_dir).expect("create the start directory");
    let start_dir = std::fs::canonicalize(&start_dir).expect("resolve the start directory");
    let record = fixture.dir().join("pane-cwd");
    let init_command = format!(
        "pwd -P > {}",
        crate::prompt_injection_fixture::agent_executor_shell_escape(&record.to_string_lossy())
    );
    let opts = WindowOptions {
        title: None,
        cwd: Some(&start_dir),
        profile: None,
        init_command: Some(&init_command),
        focus: false,
        env: None,
    };
    let window = mux
        .open_window(&opts)
        .unwrap_or_else(|error| panic!("open_window failed: {error}; {}", fixture.log_status()));
    fixture.write_log(
        "window",
        &format!("{window}\nstart directory: {}\n", start_dir.display()),
    );

    // tmux starts a `#(…)` job while it expands `-c`, before it starts the
    // pane, and lets it run in the background: wait until the pane has
    // recorded its directory, then give such a job another second.
    let read_record = || std::fs::read_to_string(&record).ok().filter(|text| text.ends_with('\n'));
    let started = eventually(Duration::from_secs(10), || read_record().is_some());
    eventually(Duration::from_secs(1), || injected.exists());
    assert!(
        !injected.exists(),
        "a `#(…)` in the start directory ran a command in the tmux server, creating {}; {}",
        injected.path.display(),
        fixture.log_status()
    );
    assert!(
        started,
        "the pane never recorded its directory; {}",
        fixture.log_status()
    );
    let recorded = read_record().unwrap_or_default();
    fixture.write_log("pane directory", &recorded);
    assert_eq!(
        recorded.trim_end_matches('\n'),
        &*start_dir.to_string_lossy(),
        "the pane must start in the directory it was given, unchanged; {}",
        fixture.log_status()
    );
}

/// What the recorded `send-keys` calls type into a pane, read as tmux reads
/// them. tmux first splits its command line into commands: a word that ends
/// in `;` ends a command (the `;` dropped), and a final `\;` is a literal
/// `;` (tmux(1), "COMMAND PARSING AND EXECUTION"); a word after the end of
/// `send-keys` would be another command. `send-keys` then takes `-t` with a
/// value and flags; after `--`, or the first other word, come its keys.
/// With `-l` every key word is sent as its characters; without it a word
/// that names a key is that key (`C-m` and `Enter` are Enter, a carriage
/// return), and any other is sent as its characters.
fn tmux_send_keys_typed(fixture: &InjectionFixture, label: &str) -> String {
    let mut typed = String::new();
    for call in fixture.cli_calls() {
        let Some(start) = call.iter().position(|word| word == "send-keys") else {
            continue;
        };
        let mut words = Vec::new();
        for (index, word) in call[start + 1..].iter().enumerate() {
            match word.strip_suffix(';') {
                Some(head) if head.ends_with('\\') => {
                    words.push(format!("{};", &head[..head.len() - 1]));
                }
                Some(head) => {
                    if !head.is_empty() {
                        words.push(head.to_string());
                    }
                    let rest = &call[start + 2 + index..];
                    assert!(
                        rest.is_empty(),
                        "{label}: tmux ends `send-keys` at {word:?} and reads {rest:?} as \
                         another command; {}",
                        fixture.log_status()
                    );
                    break;
                }
                None => words.push(word.clone()),
            }
        }
        let mut literal = false;
        let mut keys = words.iter();
        while let Some(word) = keys.next() {
            match word.as_str() {
                "-t" => {
                    keys.next();
                }
                "-l" => literal = true,
                "--" => break,
                flag if flag.starts_with('-') && flag.len() > 1 => panic!(
                    "{label}: an unexpected send-keys option {flag:?}; {}",
                    fixture.log_status()
                ),
                key => {
                    typed.push_str(&tmux_key_text(key, literal));
                    break;
                }
            }
        }
        for key in keys {
            typed.push_str(&tmux_key_text(key, literal));
        }
    }
    fixture.write_log(
        &format!("{label}: typed into the pane"),
        &format!("{typed:?}\n"),
    );
    typed
}

/// The characters one `send-keys` key word types (see
/// [`tmux_send_keys_typed`]).
fn tmux_key_text(word: &str, literal: bool) -> String {
    match word {
        "C-m" | "Enter" if !literal => "\r".to_string(),
        _ => word.to_string(),
    }
}

/// Run the agent's command line in a pane for each hostile prompt, and once
/// with a command line that ends in an escaped `\;` (as `find -exec … \;`
/// does), then run what the `send-keys` calls type into the pane's shell.
/// The typed line must be printable ASCII up to the Enter that submits it,
/// the agent must get the prompt as its one argument, and nothing in it may
/// run.
///
/// Red before the fix: the command line was typed as it is, so a prompt's
/// DEL or Ctrl-U reached the shell's line editor, which erases the quoting
/// around the prompt; and tmux read the final `\;` as a bare `;`, which the
/// shell then took as the end of the command, so the agent lost the `;`.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_tmux_run_command() {
    let fixture = InjectionFixture::new("tmux-run");
    let _env = fixture.install_fake_cli("tmux", FAKE_TMUX);
    let _socket = test_socket::Scope::enter(test_socket::unique());
    let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
    let pane: PaneId = "%1".to_string();
    // The agent gets this as its argument from `'ends in a semicolon'\;`.
    let semicolon = "ends in a semicolon;".to_string();

    fixture.for_each_prompt_with(std::slice::from_ref(&semicolon), |label, prompt| {
        let command = if prompt == semicolon {
            format!("{}\\;", fixture.agent_command("ends in a semicolon"))
        } else {
            fixture.agent_command(prompt)
        };
        mux.run_command(&pane, &command, &CommandOptions::default())
            .unwrap_or_else(|error| {
                panic!(
                    "{label}: run_command failed: {error}; {}",
                    fixture.log_status()
                )
            });
        let typed = tmux_send_keys_typed(&fixture, label);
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

/// A stand-in `tmux` for `start_session`, which creates the session only
/// when tmux says it does not exist: `has-session` fails until a
/// `new-session` call has created the session (the file `created`), and
/// every other call succeeds and prints nothing.
fn fake_tmux_creating_sessions(created: &std::path::Path) -> String {
    let created = created.display();
    format!(
        "for word in \"$@\"; do\n\
         case \"$word\" in\n\
         has-session) [ -e '{created}' ]; exit $? ;;\n\
         new-session) : > '{created}'; exit 0 ;;\n\
         esac\n\
         done\n\
         exit 0"
    )
}

/// Start a session with the agent's command line as its first command, for
/// each hostile prompt, from inside tmux (`inside_tmux`: `$TMUX` set, where
/// the backend types the line into the named session's pane) or from
/// outside (where it creates the session first and then types the line into
/// it). Then run what the `send-keys` calls type into the pane's shell, as
/// the `run_command` test does.
fn check_tmux_start_session(backend: &'static str, inside_tmux: bool) {
    let fixture = InjectionFixture::new(backend);
    let created = fixture.dir().join("tmux-session-created");
    let _env = fixture.install_fake_cli("tmux", &fake_tmux_creating_sessions(&created));
    let _socket = test_socket::Scope::enter(test_socket::unique());
    let mux = TmuxMultiplexer::with_session_name(SESSION.to_string());
    if inside_tmux {
        // The backend only checks that `$TMUX` is set.
        std::env::set_var("TMUX", "/nonexistent/ah-injection,1,0");
    } else {
        std::env::remove_var("TMUX");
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
        assert_eq!(
            fixture
                .cli_calls()
                .iter()
                .any(|call| call.iter().any(|word| word == "new-session")),
            !inside_tmux,
            "{label}: a session must be created exactly when the caller is outside tmux; {}",
            fixture.log_status()
        );
        let typed = tmux_send_keys_typed(&fixture, label);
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

/// `start_session` from inside tmux types the agent's command line into the
/// named session's pane (see [`check_tmux_start_session`]).
///
/// Red before the fix: the command line was typed as it is, so a prompt's
/// DEL or Ctrl-U reached the shell's line editor, which erases the quoting
/// around the prompt.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_tmux_start_session_inside_tmux() {
    check_tmux_start_session("tmux-start-inside", true);
}

/// `start_session` from outside tmux creates the session, then types the
/// agent's command line into it (see [`check_tmux_start_session`]).
///
/// Red before the fix, as from inside tmux.
#[test]
#[serial_test::serial(env)]
fn a_task_prompt_reaches_the_agent_byte_for_byte_through_tmux_start_session_new_session() {
    check_tmux_start_session("tmux-start-new", false);
}
