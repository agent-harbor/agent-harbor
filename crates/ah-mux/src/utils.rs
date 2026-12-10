// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared utilities for terminal multiplexer implementations

use ah_mux_core::RedactedEnv;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tracing::{debug, instrument};
use wait_timeout::ChildExt;

#[cfg(unix)]
const SIGKILL: i32 = 9;

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(unix)]
fn configure_child_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_child_group(_command: &mut Command) {}

#[cfg(unix)]
fn kill_child_group(child: &mut Child) {
    let process_group_id = -(child.id() as i32);
    // SAFETY: the child was spawned with `process_group(0)`, so its pid is
    // also the process-group id. Sending SIGKILL to the negative id kills the
    // group and prevents grandchildren from holding output pipes open forever.
    unsafe {
        let _ = kill(process_group_id, SIGKILL);
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_child_group(child: &mut Child) {
    let _ = child.kill();
}

fn pipe_reader(pipe: impl Read + Send + 'static) -> Receiver<Result<Vec<u8>, std::io::Error>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = pipe;
        let mut output = Vec::new();
        let result = reader.read_to_end(&mut output).map(|_| output);
        let _ = sender.send(result);
    });
    receiver
}

fn receive_pipe_output(
    receiver: Receiver<Result<Vec<u8>, std::io::Error>>,
    command: &str,
    stream: &str,
    timeout: Duration,
) -> Result<Vec<u8>, TimedCommandError> {
    receiver
        .recv_timeout(timeout)
        .map_err(|error| {
            let message = match error {
                RecvTimeoutError::Timeout => {
                    format!("{stream} reader did not finish before drain timeout")
                }
                RecvTimeoutError::Disconnected => format!("{stream} reader disconnected"),
            };
            TimedCommandError::Wait {
                command: command.to_string(),
                source: std::io::Error::other(message),
            }
        })?
        .map_err(|source| TimedCommandError::Wait {
            command: command.to_string(),
            source,
        })
}

// # Command lines and data
//
// A pane's command is a shell command line by the `Multiplexer` contract
// (`initial_cmd`, `init_command`, `run_command`): the caller composed it and
// quoted every word of data inside it (`AgentExecutor::shell_escape` quotes a
// task prompt). Everything else that reaches a pane — the PATH, environment
// names and values, a working directory, a title — is data.
//
// So no backend builds a shell string from data. A backend that can start a
// pane from an argv hands over the argv ([`build_env_wrapped_argv`]): the
// command line is one word of it, given to `bash -c` unchanged, and each
// `NAME=VALUE` is one word given to `env(1)`, which no shell parses. A backend
// whose terminal takes the pane's command as a single string and splits it
// itself (Tilix's `--command`) quotes every word of that argv with the one
// quoting function of this crate, [`shell_quote`], so the terminal splits it
// back into exactly that argv ([`build_env_wrapped_command`]). Wrapping an
// already quoted command line in another pair of `'…'` without escaping it is
// what this rules out: it inverts the caller's quoting, so a `$(…)`, a
// backtick or a `;` in a task prompt runs in the host shell before the
// agent's sandbox exists.
//
// A backend that can only type a command into a pane's shell (`stuff`,
// `send-keys`, `send-text`, `write text`) types [`typed_command_line`]: the
// line passes the shell's line editor before its parser, and the editor acts
// on keys whatever the quoting (DEL erases the quote before it), so only
// printable ASCII is typed. A directory goes into such a line through
// [`cd_command`].

/// Quote `word` so that a POSIX shell reads it back as exactly one word with
/// exactly these bytes, whatever it contains.
///
/// The word is put in single quotes, inside which a POSIX shell treats every
/// character literally except the single quote itself; each `'` in `word` is
/// written as `'\''` (close the quotes, an escaped quote, reopen them). See
/// POSIX.1-2017 XCU 2.2.2 "Single-Quotes":
/// <https://pubs.opengroup.org/onlinepubs/9699919799/utilities/V3_chap02.html#tag_18_02_02>.
///
/// GLib's `g_shell_parse_argv`, which Tilix uses to split its `--command`
/// string, follows the same rule and documents that unquoting the output of
/// `g_shell_quote` — which quotes the same way — always gives back the
/// original bytes: <https://docs.gtk.org/glib/func.shell_quote.html>.
///
/// This is the single quoting function of this crate: every backend that has
/// to put data into a string a shell will parse quotes it with this, so one
/// implementation is audited and tested, not one per backend. A NUL byte
/// cannot be quoted (no process argument can hold one); spawning a command
/// that contains it fails.
pub fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// Quote every word of `argv` with [`shell_quote`] and join the words with
/// spaces: the command line a POSIX shell, or GLib's `g_shell_parse_argv`,
/// splits back into exactly `argv`.
pub fn shell_join<S: AsRef<str>>(argv: &[S]) -> String {
    argv.iter().map(|word| shell_quote(word.as_ref())).collect::<Vec<_>>().join(" ")
}

/// The shell command that changes to `dir`: `cd -- 'DIR'`, the directory
/// quoted with [`shell_quote`] (it is data) and `--` ending the options, so
/// a name that starts with `-` is still a directory. A name that is not
/// valid UTF-8 is converted lossily (U+FFFD for each invalid sequence), as
/// every path this crate hands a terminal is.
pub fn cd_command(dir: &Path) -> String {
    format!("cd -- {}", shell_quote(&dir.to_string_lossy()))
}

/// The shell command line that runs the caller's command line `cmd` from
/// `dir`: [`cd_command`] and, only once it succeeded, `cmd` as it is
/// (`cd -- 'DIR' && CMD`); `cmd` alone without a directory. The backends
/// that type a command into a pane's shell, or hand one to `sh -c`, start it
/// in the pane's working directory with this.
pub fn command_line_in_dir(dir: Option<&Path>, cmd: &str) -> String {
    match dir {
        Some(dir) => format!("{} && {cmd}", cd_command(dir)),
        None => cmd.to_string(),
    }
}

/// The text to type into a pane's interactive shell to run the command
/// line `cmd`: `cmd` itself when that is plain printable ASCII, otherwise a
/// line of printable ASCII that makes the shell run exactly `cmd`.
///
/// Typed text reaches the shell's line editor (readline, zle, or the
/// terminal driver in canonical mode) before the shell's parser, and the
/// editor acts on keys whatever the quoting: DEL erases the character
/// before it, Ctrl-U the line so far, Ctrl-W a word, Tab completes (and
/// can close an open quote), ESC starts a key sequence, a newline submits
/// the line; in an ASCII locale readline reads a byte with the eighth bit
/// set as a Meta key (`convert-meta`). A prompt holding such a byte could
/// erase the quote around it and have the rest of the line run, although
/// the command line itself is quoted correctly. See the GNU Readline
/// manual, "Commands For Killing" and `convert-meta`:
/// <https://tiswww.case.edu/php/chet/readline/readline.html>.
///
/// A command line made only of printable ASCII (U+0020 to U+007E), with no
/// `!` (history expansion) and not starting with `^` (quick substitution),
/// is typed as it is, so the pane shows the command readably. Any other is
/// typed as `eval "$(printf '%b' 'TEXT')"`, where TEXT is `cmd` with every
/// byte that is not printable ASCII, and every `'`, `\` and `!`, written as
/// a `\0NNN` octal escape. Only printable ASCII is typed, so the editor
/// inserts it as it is; `printf`'s `%b` turns the escapes back into
/// exactly the bytes of `cmd` (POSIX.1-2017 XCU `printf`:
/// <https://pubs.opengroup.org/onlinepubs/9699919799/utilities/printf.html>),
/// and `eval` runs them in the shell as the typed command would have run.
/// Command substitution drops trailing newlines, which `eval` ignores.
///
/// Refuses a command line holding a NUL byte, which no shell can be handed.
pub fn typed_command_line(cmd: &str) -> Result<String, ah_mux_core::MuxError> {
    if cmd.contains('\0') {
        return Err(ah_mux_core::MuxError::ConfigurationError(
            "a command line cannot hold a NUL byte".to_string(),
        ));
    }
    let printable = |byte: u8| (b' '..=b'~').contains(&byte);
    if !cmd.starts_with('^') && cmd.bytes().all(|byte| printable(byte) && byte != b'!') {
        return Ok(cmd.to_string());
    }
    let mut escaped = String::with_capacity(cmd.len() * 2);
    for byte in cmd.bytes() {
        if printable(byte) && !matches!(byte, b'\'' | b'\\' | b'!') {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("\\0{byte:03o}"));
        }
    }
    Ok(format!("eval \"$(printf '%b' '{escaped}')\""))
}

/// The inverse of [`shell_join`] for its own output, used to redact a joined
/// command line before it is logged: `None` for any string [`shell_join`]
/// cannot have produced.
fn split_shell_joined(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut rest = line;
    loop {
        rest = rest.strip_prefix('\'')?;
        let mut word = String::new();
        loop {
            let end = rest.find('\'')?;
            word.push_str(&rest[..end]);
            rest = &rest[end + 1..];
            match rest.strip_prefix("\\''") {
                Some(after_escaped_quote) => {
                    word.push('\'');
                    rest = after_escaped_quote;
                }
                None => break,
            }
        }
        words.push(word);
        if rest.is_empty() {
            return Some(words);
        }
        rest = rest.strip_prefix(' ')?;
    }
}

/// Check that `env(1)` can set a variable called `name` from a `NAME=VALUE`
/// operand: the name must not be empty, and must hold no `=` (the operand is
/// split at its first `=`) and no NUL (no argument can hold one).
fn validate_env_name(name: &str) -> Result<(), ah_mux_core::MuxError> {
    if name.is_empty() || name.contains('=') || name.contains('\0') {
        return Err(ah_mux_core::MuxError::ConfigurationError(format!(
            "environment variable name {name:?} cannot be set: it is empty or holds '=' or NUL"
        )));
    }
    Ok(())
}

/// The argv that runs `program` (its own argv) through `env(1)` with this
/// process's `PATH` and then `env` set:
/// `["env", "PATH=<PATH>", "NAME=VALUE", ..., program...]`.
///
/// Many terminals start a pane's process from their own environment, not the
/// caller's (Tilix's primary instance, a running WezTerm mux server), so the
/// caller's `PATH` and the pane's variables travel in the argv. Each
/// `NAME=VALUE` is one argument that `env(1)` splits at its first `=`; no shell
/// reads it, so a value may hold any byte but NUL. `PATH` comes first, so a
/// later operand is never taken for an option of `env(1)`, and a `PATH` in
/// `env` overrides it, as an assignment later in the list wins.
///
/// # Errors
///
/// [`MuxError::ConfigurationError`](ah_mux_core::MuxError::ConfigurationError)
/// when a variable name cannot be set (see `validate_env_name`).
pub fn env_argv(
    env: Option<&[(&str, &str)]>,
    program: &[&str],
) -> Result<Vec<String>, ah_mux_core::MuxError> {
    let env = env.unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_default();
    let mut argv = Vec::with_capacity(2 + env.len() + program.len());
    argv.push("env".to_string());
    argv.push(format!("PATH={path}"));
    for (name, value) in env {
        validate_env_name(name)?;
        argv.push(format!("{name}={value}"));
    }
    // Names only: the values may be credentials.
    debug!(
        names = ?env.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        "Wrapping command with PATH and environment variables"
    );
    argv.extend(program.iter().map(|word| word.to_string()));
    Ok(argv)
}

/// The argv that runs the shell command line `cmd` with `bash -c`, with this
/// process's `PATH` and `env` set by `env(1)` (see [`env_argv`]):
/// `["env", "PATH=<PATH>", "NAME=VALUE", ..., "bash", "-c", cmd]`.
///
/// Hand it to a terminal that starts a pane from an argv: no word is quoted
/// or parsed by a shell on the way, so `cmd` reaches `bash -c` byte for byte.
///
/// # Errors
///
/// As [`env_argv`].
// Like `build_env_wrapped_command`, the span records the variables' names
// only: neither `cmd` nor a value.
#[instrument(skip_all, fields(env_vars = ?env.map(RedactedEnv)))]
pub fn build_env_wrapped_argv(
    cmd: &str,
    env: Option<&[(&str, &str)]>,
) -> Result<Vec<String>, ah_mux_core::MuxError> {
    env_argv(env, &["bash", "-c", cmd])
}

/// [`build_env_wrapped_argv`] as one command line: every word quoted with
/// [`shell_quote`] and joined with [`shell_join`], for a terminal that takes
/// the pane's command as a single string and splits it into an argv itself
/// (Tilix's `--command`, split by GLib's `g_shell_parse_argv` without a
/// shell). The terminal gets back exactly the argv of
/// [`build_env_wrapped_argv`]; `cmd` is quoted once, as one word, never
/// wrapped around unescaped.
///
/// # Example
///
/// ```rust,ignore
/// use ah_mux::utils::build_env_wrapped_command;
///
/// let cmd = build_env_wrapped_command("echo 'hi'", Some(&[("MY_VAR", "a b")]))?;
/// // "'env' 'PATH=/usr/bin:...' 'MY_VAR=a b' 'bash' '-c' 'echo '\''hi'\'''"
/// ```
///
/// It puts every value of `env` on the argv of a process, which any local
/// user can read (`/proc/<pid>/cmdline`): never use it for a pane's
/// environment, whose values are credentials and travel through
/// [`crate::pane_env::PaneEnvLauncher`] instead.
///
/// Neither the span nor any event of this function records `cmd` or an
/// environment value. Log the result through [`sanitize_args_for_logging`],
/// which elides the values.
///
/// # Errors
///
/// As [`env_argv`].
#[instrument(skip_all, fields(env_vars = ?env.map(RedactedEnv)))]
pub fn build_env_wrapped_command(
    cmd: &str,
    env: Option<&[(&str, &str)]>,
) -> Result<String, ah_mux_core::MuxError> {
    Ok(shell_join(&build_env_wrapped_argv(cmd, env)?))
}

/// Rewrite, for a log line, the `NAME=VALUE` operands that follow an `env`
/// word in `words`: `PATH=<value>` becomes `PATH=$PATH` (it is long and
/// known) and every other value becomes `<elided>` (it may be a credential).
/// The operands end at the first word without `=`, the program `env` runs.
fn redact_env_operands(words: &mut [String]) {
    let mut in_operands = false;
    for word in words.iter_mut() {
        if in_operands {
            if let Some((name, _)) = word.split_once('=') {
                *word = if name == "PATH" {
                    "PATH=$PATH".to_string()
                } else {
                    format!("{name}=<elided>")
                };
                continue;
            }
        }
        in_operands = word == "env";
    }
}

/// Sanitize one argument that holds a whole command line for logging.
///
/// Handles the command line of [`build_env_wrapped_command`] (its `env`
/// operands are redacted by `redact_env_operands`) and the older unquoted
/// `env PATH=… bash …` form (its PATH and the variables after it are
/// replaced with `PATH=$PATH`). Anything else is returned unchanged.
fn sanitize_command_line_arg(arg: &str) -> String {
    if let Some(mut words) = split_shell_joined(arg).filter(|words| words.len() > 1) {
        if words[0] == "env" {
            redact_env_operands(&mut words);
            return shell_join(&words);
        }
    }
    if arg.starts_with("env PATH=") || arg.starts_with("env ") && arg.contains("PATH=") {
        // Replace the actual PATH value with $PATH placeholder
        let after_equals = arg.find('=').map(|i| &arg[i + 1..]).unwrap_or("");
        if let Some(bash_pos) = after_equals.find(" bash ") {
            format!("env PATH=$PATH {}", &after_equals[bash_pos..])
        } else {
            "env PATH=$PATH bash -c '...'".to_string()
        }
    } else {
        arg.to_string()
    }
}

/// What a value withheld from a log line is shown as.
pub(crate) const REDACTED: &str = "<redacted>";

/// Flags after which the multiplexer CLIs this crate drives take one
/// environment assignment, `KEY=VALUE`, for the new pane: tmux's `-e`
/// (`new-session`, `new-window`, `split-window`, `respawn-pane`) and kitty's
/// `--env` (`launch`).
///
/// See: <https://man7.org/linux/man-pages/man1/tmux.1.html> ("-e environment")
/// and <https://sw.kovidgoyal.net/kitty/launch/#cmdoption-launch-env>.
const ENV_ASSIGNMENT_FLAGS: &[&str] = &["-e", "--env"];

/// `KEY=VALUE` as `KEY=<redacted>`; anything else as `<redacted>`.
fn redact_env_assignment(assignment: &str) -> String {
    match assignment.split_once('=') {
        Some((key, _)) if !key.is_empty() => format!("{key}={REDACTED}"),
        _ => REDACTED.to_string(),
    }
}

/// Sanitize command arguments for logging.
///
/// * The value of every environment assignment a multiplexer CLI is given
///   (`-e KEY=VALUE`, `--env KEY=VALUE`, `--env=KEY=VALUE`, see
///   [`ENV_ASSIGNMENT_FLAGS`]) becomes `KEY=<redacted>`: it is a pane's
///   environment, which carries credentials, and the log must not (see
///   `ah_mux_core::RedactedEnv`). The names stay: they are diagnostic. Only
///   an argument that is an assignment is redacted, so a flag of another
///   program with the same spelling (`screen -e ^Aa`) still logs as it is.
/// * The `NAME=VALUE` operands of an `env` command, given as separate
///   arguments or inside one command-line argument (see
///   `sanitize_command_line_arg`), keep their names; `PATH`'s value becomes
///   `$PATH` and every other value `<elided>`. The structure of the command
///   is preserved for debugging.
///
/// # Arguments
///
/// * `args` - Command arguments to sanitize
///
/// # Returns
///
/// A vector of sanitized argument strings suitable for logging
pub fn sanitize_args_for_logging<S: AsRef<str>>(args: &[S]) -> Vec<String> {
    let mut sanitized = Vec::with_capacity(args.len());
    let mut assignment_follows = false;
    for arg in args {
        let arg = arg.as_ref();
        if assignment_follows && arg.contains('=') {
            sanitized.push(redact_env_assignment(arg));
            assignment_follows = false;
            continue;
        }
        assignment_follows = ENV_ASSIGNMENT_FLAGS.contains(&arg);
        match arg.split_once('=') {
            // `--env=KEY=VALUE`: a long flag with its assignment attached.
            Some((flag, assignment))
                if flag.starts_with("--") && ENV_ASSIGNMENT_FLAGS.contains(&flag) =>
            {
                sanitized.push(format!("{flag}={}", redact_env_assignment(assignment)));
            }
            _ => sanitized.push(sanitize_command_line_arg(arg)),
        }
    }
    redact_env_operands(&mut sanitized);
    sanitized
}

/// Sanitize a Command struct for logging (see [`sanitize_args_for_logging`]).
///
/// This is a convenience wrapper around `sanitize_args_for_logging` that works with
/// `std::process::Command` structs, extracting the program and arguments and formatting
/// them for logging. The environment the command sets for its child is not
/// rendered.
///
/// # Arguments
///
/// * `cmd` - The Command struct to sanitize
///
/// # Returns
///
/// A formatted string suitable for logging, with PATH values replaced
///
/// # Example
///
/// ```rust,ignore
/// use std::process::Command;
/// use ah_mux::utils::sanitize_command_for_logging;
///
/// let mut cmd = Command::new("wezterm");
/// cmd.arg("cli").arg("--prefer-mux");
/// let sanitized = sanitize_command_for_logging(&cmd);
/// // Returns: "\"wezterm\" [\"cli\", \"--prefer-mux\"]"
/// ```
pub fn sanitize_command_for_logging(cmd: &std::process::Command) -> String {
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
    format!("{:?} {:?}", program, sanitize_args_for_logging(&args))
}

/// Run an availability or version probe of an installed tool (`tmux -V`,
/// `kitty --version`, …) bounded by
/// [`ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT`].
///
/// A tool that never answers (a wrapper waiting on a lock, a GUI binary that
/// starts its window instead, an updater prompt) is killed — on Unix with its
/// whole process group — and the probe answers `None` with a warning naming
/// the command line; a tool that is not installed answers `None` quietly.
pub(crate) fn probe_output(command: Command) -> Option<Output> {
    probe_output_within(
        command,
        ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT,
    )
}

/// [`probe_output`] with an explicit limit.
pub(crate) fn probe_output_within(command: Command, timeout: Duration) -> Option<Output> {
    match ah_proc_contain::bounded_output::probe_output(command, timeout) {
        Ok(output) => Some(output),
        Err(error) if error.is_not_found() => {
            debug!(error = %error, "probed tool is not installed");
            None
        }
        Err(error) => {
            tracing::warn!(error = %error, "probe of an installed tool failed; treating it as unavailable");
            None
        }
    }
}

/// Whether a probe of an installed tool (see [`probe_output`]) exits
/// successfully.
pub(crate) fn probe_succeeds(command: Command) -> bool {
    probe_output(command).is_some_and(|output| output.status.success())
}

/// Error returned by [`command_output_with_timeout`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum TimedCommandError {
    /// The child process could not be spawned.
    #[error("failed to spawn {command}: {source}")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    /// The stdin payload could not be written to the child process.
    #[error("failed to write stdin for {command}: {source}")]
    Stdin {
        command: String,
        #[source]
        source: std::io::Error,
    },
    /// Waiting for the child process failed.
    #[error("failed to wait for {command}: {source}")]
    Wait {
        command: String,
        #[source]
        source: std::io::Error,
    },
    /// The process exceeded the configured timeout and was terminated.
    #[error("{command} timed out after {timeout:?}")]
    Timeout {
        command: String,
        timeout: Duration,
        output: Output,
    },
}

impl TimedCommandError {
    /// Return the underlying I/O error kind when the failure came from the OS.
    pub(crate) fn io_kind(&self) -> Option<std::io::ErrorKind> {
        match self {
            Self::Spawn { source, .. } | Self::Stdin { source, .. } | Self::Wait { source, .. } => {
                Some(source.kind())
            }
            Self::Timeout { .. } => None,
        }
    }
}

/// Run a command and collect stdout/stderr, killing it if it exceeds `timeout`.
///
/// Some terminal control CLIs can block indefinitely when GUI automation,
/// remote-control sockets, or desktop permissions are unavailable. This helper
/// provides a single bounded subprocess path for those adapters. The command's
/// stdout and stderr are always piped so callers can include partial output in
/// diagnostics after failures and timeouts.
pub(crate) fn command_output_with_timeout(
    mut command: Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output, TimedCommandError> {
    let command_display = sanitize_command_for_logging(&command);
    let deadline = Instant::now() + timeout;

    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_child_group(&mut command);

    let mut child = command.spawn().map_err(|source| TimedCommandError::Spawn {
        command: command_display.clone(),
        source,
    })?;

    let stdout = child.stdout.take().ok_or_else(|| TimedCommandError::Wait {
        command: command_display.clone(),
        source: std::io::Error::other("child stdout was not piped"),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| TimedCommandError::Wait {
        command: command_display.clone(),
        source: std::io::Error::other("child stderr was not piped"),
    })?;
    let stdout_reader = pipe_reader(stdout);
    let stderr_reader = pipe_reader(stderr);

    if let Some(input) = stdin {
        let write_result = child
            .stdin
            .take()
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "child stdin was not piped")
            })
            .and_then(|mut child_stdin| child_stdin.write_all(input));

        if let Err(source) = write_result {
            kill_child_group(&mut child);
            let _ = child.wait();
            let _ = receive_pipe_output(
                stdout_reader,
                &command_display,
                "stdout",
                Duration::from_secs(1),
            );
            let _ = receive_pipe_output(
                stderr_reader,
                &command_display,
                "stderr",
                Duration::from_secs(1),
            );
            return Err(TimedCommandError::Stdin {
                command: command_display,
                source,
            });
        }
    }

    let wait_result = child.wait_timeout(timeout).map_err(|source| TimedCommandError::Wait {
        command: command_display.clone(),
        source,
    })?;

    let timed_out = wait_result.is_none();
    let status = if let Some(status) = wait_result {
        status
    } else {
        kill_child_group(&mut child);
        child.wait().map_err(|source| TimedCommandError::Wait {
            command: command_display.clone(),
            source,
        })?
    };

    // If the direct child exits while a background descendant still has the
    // inherited pipe handles open, `read_to_end` would otherwise wait forever.
    // Give normal reader threads the remaining command budget, then terminate
    // the process group and collect once the descendants release the pipes.
    let drain_timeout = if timed_out {
        Duration::from_secs(1)
    } else {
        deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| Duration::from_secs(1))
    };
    let stdout = match receive_pipe_output(stdout_reader, &command_display, "stdout", drain_timeout)
    {
        Ok(output) => output,
        Err(error) => {
            kill_child_group(&mut child);
            return Err(error);
        }
    };
    let stderr = match receive_pipe_output(
        stderr_reader,
        &command_display,
        "stderr",
        Duration::from_secs(1),
    ) {
        Ok(output) => output,
        Err(error) => {
            kill_child_group(&mut child);
            return Err(error);
        }
    };

    let output = Output {
        status,
        stdout,
        stderr,
    };

    if timed_out {
        Err(TimedCommandError::Timeout {
            command: command_display,
            timeout,
            output,
        })
    } else {
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the `#[cfg(unix)]` tests below run commands of their own.
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    // Duration/Instant and the two log helpers are only referenced by the
    // `#[cfg(not(windows))]` timeout-regression tests below.
    #[cfg(not(windows))]
    use std::time::{Duration, Instant};

    #[cfg(not(windows))]
    fn unique_test_log_path(test_name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ah-mux-{}-{}-{}.log",
            test_name,
            std::process::id(),
            nanos
        ))
    }

    #[cfg(not(windows))]
    fn log_status(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {}, size: {} bytes", path.display(), size)
    }

    /// A probe of a tool that never answers is abandoned at its limit and
    /// answers `None`; its process group is killed.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_hung_tool_probe_is_bounded_and_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(format!(
            "sleep 600 & echo $! > '{}'; wait",
            pid_file.display()
        ));
        let started = Instant::now();
        assert!(probe_output_within(command, Duration::from_millis(300)).is_none());
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        let payload: i32 = std::fs::read_to_string(&pid_file)
            .expect("the shim recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        let gone_by = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks for existence.
        while unsafe { libc::kill(payload, 0) } == 0 && Instant::now() < gone_by {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: as above.
        assert_ne!(
            unsafe { libc::kill(payload, 0) },
            0,
            "the payload {payload} survived"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_tool_probe_returns_the_answer_and_a_missing_tool_is_unavailable() {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg("echo 'tool 1.2'");
        let output = probe_output(command).expect("the tool answers");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "tool 1.2\n");
        assert!(!probe_succeeds(Command::new("/nonexistent/ah-mux-probe")));
    }

    /// Strings that break naive quoting: quotes of both kinds, backslashes
    /// next to quotes, expansions, globbing, braces, a leading `-`, control
    /// whitespace, non-ASCII and the empty string.
    const AWKWARD_WORDS: &[&str] = &[
        "",
        "plain",
        "two words",
        "it's",
        "''",
        "'\\''",
        "\\",
        "a\\'b",
        "end\\",
        "\"double\" \\\"escaped\\\"",
        "$(touch /tmp/never) `touch /tmp/never` ${HOME} $HOME",
        "a; b && c | d > e < f & g",
        "*?[a-z] ~ ~root {a,b} !!",
        "-n",
        "--flag=value",
        "line one\nline two\n",
        "tab\there\rcr",
        "# not a comment",
        "é ü 😀",
    ];

    /// `shell_quote` gives back exactly the word, as one word, when a POSIX
    /// shell reads it: the property every backend's quoting relies on.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn shell_quote_reads_back_as_the_same_word_in_a_posix_shell() {
        for word in AWKWARD_WORDS {
            let script = format!("printf '%s\\0' {}", shell_quote(word));
            let output =
                Command::new("sh").arg("-c").arg(&script).reliable_output().expect("run sh");
            assert!(output.status.success(), "{word:?}: {output:?}");
            let mut expected = word.as_bytes().to_vec();
            expected.push(0);
            assert_eq!(
                output.stdout,
                expected,
                "{word:?} quoted as {}",
                shell_quote(word)
            );
        }
    }

    /// `shell_join` gives back exactly the argv, word for word, when a POSIX
    /// shell or GLib's `g_shell_parse_argv` (Tilix) splits it; its own
    /// inverse, used to redact logs, does too, and refuses anything else.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn shell_join_splits_back_into_the_same_argv() {
        let argv: Vec<String> = AWKWARD_WORDS.iter().map(|word| word.to_string()).collect();
        let joined = shell_join(&argv);
        assert_eq!(
            crate::prompt_injection_fixture::glib_shell_parse_argv(&joined).expect("glib split"),
            argv
        );
        assert_eq!(split_shell_joined(&joined), Some(argv.clone()));
        let script = format!("printf '%s\\0' {joined}");
        let output = Command::new("sh").arg("-c").arg(&script).reliable_output().expect("run sh");
        let expected: Vec<u8> =
            argv.iter().flat_map(|word| word.bytes().chain(std::iter::once(0))).collect();
        assert_eq!(output.stdout, expected);
        for not_joined in [
            "env PATH=/x bash",
            "'open",
            "'a''b'",
            "'a'  'b'",
            "'a' ",
            "",
        ] {
            assert_eq!(split_shell_joined(not_joined), None, "{not_joined:?}");
        }
    }

    /// `command_line_in_dir` runs the command in exactly the directory,
    /// whatever its name holds (blanks, quotes, `$(…)`, a leading `-`, line
    /// breaks), and runs nothing of the name; when `cd` fails, the command
    /// does not run at all.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn command_line_in_dir_runs_the_command_in_any_directory_name() {
        let root = tempfile::tempdir().expect("create a temporary directory");
        let run = |line: &str| {
            Command::new("sh")
                .arg("-c")
                .arg(line)
                .current_dir(root.path())
                .reliable_output()
                .expect("run sh")
        };
        for name in AWKWARD_WORDS.iter().filter(|name| !name.is_empty() && !name.contains('/')) {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).expect("create the directory");
            let output = run(&command_line_in_dir(Some(&dir), "pwd"));
            assert!(output.status.success(), "{name:?}: {output:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                format!("{}\n", dir.display()),
                "{name:?}: {}",
                command_line_in_dir(Some(&dir), "pwd")
            );
        }
        let missing = root.path().join("missing dir; echo name ran");
        let output = run(&command_line_in_dir(Some(&missing), "echo command ran"));
        assert!(!output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(command_line_in_dir(None, "echo x"), "echo x");
    }

    /// Words with the keys a line editor acts on: DEL, Ctrl-U, Ctrl-W, Tab,
    /// ESC, line breaks, a byte with the eighth bit set as UTF-8 encodes
    /// U+0085, history expansion and quick substitution.
    const KEY_WORDS: &[&str] = &[
        "\u{7f}; touch /tmp/never; #",
        "x\u{15}touch /tmp/never\n",
        "a\u{17}b\tc\u{1b}[A\u{3}\u{4}\u{1a}",
        "line one\nline two\r\n",
        "é ü 😀 \u{85} \u{a0}",
        "!! !$ !-1",
        "^old^new",
    ];

    /// `typed_command_line` types only printable ASCII, leaves a plain
    /// command line as it is, and makes a shell run exactly the command
    /// line it was given, whatever bytes that holds.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn typed_command_line_types_printable_ascii_that_runs_the_same_command() {
        for plain in ["ah run 'it'\\''s' --x=1", "cd -- '/tmp/a b' && agent 'p'"] {
            assert_eq!(typed_command_line(plain).expect("plain"), plain);
        }
        assert!(typed_command_line("a\0b").is_err());
        for word in AWKWARD_WORDS.iter().chain(KEY_WORDS) {
            let command = format!("printf '%s\\0' {}", shell_quote(word));
            let typed = typed_command_line(&command).expect("typed command line");
            assert!(
                typed.bytes().all(|byte| (b' '..=b'~').contains(&byte)),
                "{word:?} typed as {typed:?}"
            );
            for shell in ["sh", "bash"] {
                let output = Command::new(shell)
                    .arg("-c")
                    .arg(&typed)
                    .reliable_output()
                    .expect("run the shell");
                assert!(output.status.success(), "{shell} {word:?}: {output:?}");
                let mut expected = word.as_bytes().to_vec();
                expected.push(0);
                assert_eq!(output.stdout, expected, "{shell} {word:?} typed as {typed}");
            }
        }
    }

    /// The argv puts `env`, then this process's PATH, then each variable
    /// unchanged, then `bash -c` and the command, each as one word.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_argv_keeps_every_word_whole() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let cmd = "agent 'it'\\''s $(touch /tmp/never)'; echo `id`";
        let env_vars = [("MY_VAR", "two words 'q' \"d\" $HOME"), ("ANOTHER", "")];
        let argv = build_env_wrapped_argv(cmd, Some(&env_vars)).expect("wrap");
        assert_eq!(
            argv,
            [
                "env".to_string(),
                format!("PATH={original_path}"),
                "MY_VAR=two words 'q' \"d\" $HOME".to_string(),
                "ANOTHER=".to_string(),
                "bash".to_string(),
                "-c".to_string(),
                cmd.to_string(),
            ]
        );
        assert_eq!(
            build_env_wrapped_argv(cmd, Some(&[])).expect("wrap"),
            build_env_wrapped_argv(cmd, None).expect("wrap")
        );
    }

    /// Run through `env(1)` and `bash -c`, the argv hands each variable to
    /// the command unchanged, whatever bytes it holds, and runs nothing in
    /// it.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_argv_delivers_values_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("ran");
        let value = format!(
            "two words 'single' \"double\" $(touch {m}) `touch {m}`; \\ end\nline",
            m = marker.display()
        );
        let argv = build_env_wrapped_argv(
            "printf '%s' \"$AH_MUX_VALUE\"",
            Some(&[("AH_MUX_VALUE", value.as_str())]),
        )
        .expect("wrap");
        let output = Command::new(&argv[0]).args(&argv[1..]).reliable_output().expect("run env");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), value);
        assert!(!marker.exists(), "a value ran a command");
    }

    /// `env(1)` cannot set a variable whose name is empty or holds `=` or
    /// NUL; such a name is refused rather than set wrongly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_env_argv_refuses_names_env_cannot_set() {
        for name in ["", "A=B", "A\0B"] {
            let result = env_argv(Some(&[(name, "v")]), &["true"]);
            assert!(
                matches!(result, Err(ah_mux_core::MuxError::ConfigurationError(_))),
                "{name:?}: {result:?}"
            );
        }
        let argv = env_argv(Some(&[("PATH", "/caller/bin")]), &["true"]).expect("PATH may be set");
        assert_eq!(
            argv[2], "PATH=/caller/bin",
            "the caller's PATH comes last and wins"
        );
    }

    /// The `--command` form quotes every word once: it is the argv of
    /// `build_env_wrapped_argv`, joined with `shell_join`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_quotes_each_word_once() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let wrapped =
            build_env_wrapped_command("echo 'hi'", Some(&[("MY_VAR", "a b")])).expect("wrap");
        assert_eq!(
            wrapped,
            format!(
                "'env' {} 'MY_VAR=a b' 'bash' '-c' 'echo '\\''hi'\\'''",
                shell_quote(&format!("PATH={original_path}"))
            )
        );
    }

    /// A logged command line keeps its structure and the variables' names,
    /// but not the PATH or any value, in all three forms: the quoted
    /// `--command` string, an argv, and the older unquoted string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sanitize_for_logging_elides_env_values() {
        let joined = shell_join(&[
            "env",
            "PATH=/secret/bin",
            "TOKEN=hunter2 x",
            "bash",
            "-c",
            "agent 'p'",
        ]);
        let sanitized = sanitize_args_for_logging(&["--command", &joined]);
        assert_eq!(sanitized[0], "--command");
        assert_eq!(
            sanitized[1],
            "'env' 'PATH=$PATH' 'TOKEN=<elided>' 'bash' '-c' 'agent '\\''p'\\'''"
        );

        let mut command = Command::new("wezterm");
        command.args([
            "cli",
            "split-pane",
            "--",
            "env",
            "PATH=/secret/bin",
            "TOKEN=hunter2",
            "bash",
            "-c",
            "agent",
        ]);
        let logged = sanitize_command_for_logging(&command);
        assert!(
            !logged.contains("hunter2") && !logged.contains("/secret/bin"),
            "{logged}"
        );
        assert!(
            logged.contains("TOKEN=<elided>") && logged.contains("PATH=$PATH"),
            "{logged}"
        );
        assert!(logged.contains("\"agent\""), "{logged}");

        // The older form keeps its own rewrite (unchanged): everything up to
        // ` bash ` is replaced, the values with it.
        let legacy = sanitize_args_for_logging(&["env PATH=/secret/bin TOKEN=x bash -c 'agent'"]);
        assert_eq!(legacy.len(), 1);
        assert!(legacy[0].starts_with("env PATH=$PATH "), "{legacy:?}");
        assert!(legacy[0].ends_with(" bash -c 'agent'"), "{legacy:?}");
        assert!(
            !legacy[0].contains("/secret/bin") && !legacy[0].contains("TOKEN"),
            "{legacy:?}"
        );
    }

    /// Test sanitization of command arguments for logging
    #[test]
    #[serial_test::parallel(env)]
    fn test_sanitize_args_for_logging() {
        let args = vec![
            "--command",
            "env PATH=/usr/local/bin:/usr/bin:/bin bash -c 'echo test'",
            "--title",
            "test",
        ];

        let sanitized = sanitize_args_for_logging(&args);

        assert_eq!(sanitized[0], "--command");
        assert!(
            sanitized[1].contains("PATH=$PATH"),
            "PATH value should be replaced"
        );
        assert!(
            !sanitized[1].contains("/usr/local/bin"),
            "Actual PATH should be removed"
        );
        assert_eq!(sanitized[2], "--title");
        assert_eq!(sanitized[3], "test");
    }

    /// Test sanitization with various PATH formats
    #[test]
    #[serial_test::parallel(env)]
    fn test_sanitize_args_various_formats() {
        let args = vec![
            "env PATH=/usr/bin:/bin bash -c 'test'",
            "env PATH=/path/with spaces/bin bash -c 'test'",
            "regular argument",
            "env OTHER=value PATH=/usr/bin bash -c 'test'",
        ];

        let sanitized = sanitize_args_for_logging(&args);

        // First arg should be sanitized
        assert!(sanitized[0].contains("PATH=$PATH"));
        // Second arg should be sanitized
        assert!(sanitized[1].contains("PATH=$PATH"));
        // Third arg should remain unchanged
        assert_eq!(sanitized[2], "regular argument");
        // Fourth arg should be sanitized
        assert!(sanitized[3].contains("PATH=$PATH"));
    }

    /// A multiplexer CLI's environment assignments (`-e KEY=VALUE` for tmux,
    /// `--env KEY=VALUE` and `--env=KEY=VALUE` for kitty) are a pane's
    /// credentials: the log keeps each name and never the value.
    #[test]
    #[serial_test::parallel(env)]
    fn sanitize_args_redacts_env_assignment_values() {
        let args = [
            "launch",
            "--env",
            "SECRET_TOKEN=xyz123",
            "--env=OTHER_KEY=abc456",
            "-e",
            "TMUX_KEY=def789",
            "-e",
            "=no-key-value",
            "--title",
            "t",
        ];

        let sanitized = sanitize_args_for_logging(&args);

        assert_eq!(
            sanitized,
            [
                "launch",
                "--env",
                "SECRET_TOKEN=<redacted>",
                "--env=OTHER_KEY=<redacted>",
                "-e",
                "TMUX_KEY=<redacted>",
                "-e",
                "<redacted>",
                "--title",
                "t",
            ]
        );
    }

    /// Only an assignment after the flag is redacted: another program's flag
    /// of the same spelling keeps its argument (`screen -e ^Aa`).
    #[test]
    #[serial_test::parallel(env)]
    fn sanitize_args_keeps_arguments_that_are_not_assignments() {
        let args = ["-e", "^Aa", "-S", "ah", "--env", "--title", "t"];
        assert_eq!(sanitize_args_for_logging(&args), args);
    }

    /// A `Command` is rendered through the same redaction, and never with the
    /// environment it sets for its child. `TimedCommandError` messages, which
    /// callers log, are built from this rendering.
    #[test]
    #[serial_test::parallel(env)]
    fn sanitize_command_redacts_env_assignments_and_omits_the_child_env() {
        let mut command = Command::new("kitty");
        command
            .args(["@", "launch", "--env", "SECRET_TOKEN=xyz123"])
            .env("CHILD_SECRET", "child-value");

        assert_eq!(
            sanitize_command_for_logging(&command),
            r#""kitty" ["@", "launch", "--env", "SECRET_TOKEN=<redacted>"]"#
        );
    }

    /// Building an env-wrapped command logs the variables' names only: its
    /// span recorded `cmd` (into which WezTerm builds `export KEY='VALUE'`
    /// statements) and an event logged the environment slice with `{:?}`.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn build_env_wrapped_command_never_logs_env_values() {
        let env = [("SECRET_TOKEN", "xyz123")];
        let (wrapped, logs) =
            crate::test_log_capture::capture_logs("build-env-wrapped-command-env-values", || {
                build_env_wrapped_command("export SECRET_TOKEN='xyz123' && echo hi", Some(&env))
                    .expect("a settable name")
            });

        assert!(
            wrapped.contains("'SECRET_TOKEN=xyz123' 'bash' '-c'"),
            "the command itself must still carry the value: {}",
            logs.location()
        );
        logs.assert_env_value_never_logged("SECRET_TOKEN", "xyz123");
    }

    /// Verifies external command helpers terminate hung child processes before
    /// nextest's per-test timeout can kill the test process.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(windows))]
    fn test_command_output_with_timeout_kills_hung_process() {
        let log_path = unique_test_log_path("command-output-timeout");
        std::fs::write(&log_path, "starting hung process timeout regression test\n")
            .expect("write test log");

        let mut command = Command::new("sh");
        command.args(["-c", "printf started; sleep 5"]);

        let started = Instant::now();
        let timeout = Duration::from_secs(1);
        let result = command_output_with_timeout(command, None, timeout);
        let elapsed = started.elapsed();

        let TimedCommandError::Timeout {
            timeout, output, ..
        } = result.expect_err("hung command should time out")
        else {
            panic!("expected timeout error; {}", log_status(&log_path));
        };

        std::fs::write(
            &log_path,
            format!(
                "timeout={timeout:?}\nelapsed={elapsed:?}\nstdout={}\nstderr={}\n",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
        .expect("write timeout diagnostics");

        assert_eq!(timeout, Duration::from_secs(1));
        assert!(
            elapsed < Duration::from_secs(3),
            "timeout helper waited too long ({elapsed:?}); {}",
            log_status(&log_path)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("started"),
            "partial stdout should be preserved after timeout; {}",
            log_status(&log_path)
        );
    }

    /// Verifies that descendants holding inherited stdout handles cannot make
    /// the helper block after the direct child has already exited.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(windows))]
    fn test_command_output_with_timeout_kills_pipe_holding_descendant() {
        let log_path = unique_test_log_path("command-output-pipe-descendant");
        std::fs::write(
            &log_path,
            "starting pipe-holding descendant regression test\n",
        )
        .expect("write test log");

        let mut command = Command::new("sh");
        command.args(["-c", "printf started; sleep 5 &"]);

        let started = Instant::now();
        let result = command_output_with_timeout(command, None, Duration::from_secs(1));
        let elapsed = started.elapsed();

        std::fs::write(
            &log_path,
            format!("elapsed={elapsed:?}\nresult={result:?}\n"),
        )
        .expect("write descendant diagnostics");

        assert!(
            elapsed < Duration::from_secs(3),
            "pipe-holding descendant kept the helper blocked ({elapsed:?}); {}",
            log_status(&log_path)
        );
        assert!(
            result.is_err(),
            "helper should report an incomplete pipe drain after killing descendants; {}",
            log_status(&log_path)
        );
    }

    /// Verifies that the timeout helper drains output while the child runs.
    ///
    /// Waiting for process exit before reading stdout can deadlock when a
    /// terminal-control command prints enough JSON to fill the OS pipe buffer.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(windows))]
    fn test_command_output_with_timeout_drains_large_stdout() {
        let log_path = unique_test_log_path("command-output-large-stdout");
        std::fs::write(&log_path, "starting large stdout regression test\n")
            .expect("write test log");

        let mut command = Command::new("sh");
        command.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=256 2>/dev/null; printf done >&2",
        ]);

        let output = command_output_with_timeout(command, None, Duration::from_secs(2))
            .unwrap_or_else(|error| {
                panic!(
                    "large stdout command failed: {error}; {}",
                    log_status(&log_path)
                )
            });

        std::fs::write(
            &log_path,
            format!(
                "stdout_len={}\nstderr={}\n",
                output.stdout.len(),
                String::from_utf8_lossy(&output.stderr)
            ),
        )
        .expect("write large stdout diagnostics");

        assert!(
            output.status.success(),
            "command should succeed; {}",
            log_status(&log_path)
        );
        assert_eq!(
            output.stdout.len(),
            256 * 1024,
            "large stdout should be captured completely; {}",
            log_status(&log_path)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "done",
            "stderr should be captured while stdout is drained; {}",
            log_status(&log_path)
        );
    }
}
