// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared utilities for terminal multiplexer implementations

use ah_mux_core::RedactedEnv;
use std::io::{Read, Write};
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

/// Wrap a command with PATH and optional environment variables for execution in bash
///
/// Many terminal multiplexers require explicit PATH propagation when executing commands
/// via command-line flags. This helper ensures the command runs with the current PATH
/// environment and any additional environment variables specified.
///
/// # Arguments
///
/// * `cmd` - The command to wrap
/// * `env` - Optional slice of environment variable key-value pairs to set
///
/// # Returns
///
/// A bash command string with PATH and environment variables properly set
///
/// # Example
///
/// ```rust,ignore
/// use ah_mux::utils::build_env_wrapped_command;
///
/// let cmd = build_env_wrapped_command("echo hello", None);
/// // Returns: "env PATH=/usr/bin:... bash -c 'echo hello'"
///
/// let cmd = build_env_wrapped_command("echo hello", Some(&[("MY_VAR", "value")]));
/// // Returns: "env PATH=/usr/bin:... MY_VAR=value bash -c 'echo hello'"
/// ```
///
/// Never use it for a pane's environment: the result is a command line, so
/// every value in `env` (and in `cmd`) ends up on the argv of a process, which
/// any local user can read, and neither the values nor `cmd` are quoted for
/// the shell. A pane's environment travels through
/// [`crate::pane_env::PaneEnvLauncher`] instead.
///
/// Neither the span nor any event of this function records `cmd` or an
/// environment value, and the values are a pane's credentials. Log the result
/// through [`env_wrapped_command_for_logging`] instead.
#[instrument(skip_all, fields(env_vars = ?env.map(RedactedEnv)))]
pub fn build_env_wrapped_command(cmd: &str, env: Option<&[(&str, &str)]>) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    // Escape spaces with backslash so bash sees a single PATH element.
    // Using "\\s" is not shell escaping and breaks paths like "Program Files".
    let escaped_path = path.replace(' ', "\\ ");
    debug!("Wrapping command with PATH environment");

    if let Some(env_slice) = env.filter(|env_slice| !env_slice.is_empty()) {
        debug!(env_vars = %RedactedEnv(env_slice), "Adding environment variables");
    }
    debug!(
        "Wrapping command with environment: PATH + {} additional vars",
        env.map(|e| e.len()).unwrap_or(0)
    );

    render_env_wrapped_command(cmd, &escaped_path, env, false)
}

/// The command [`build_env_wrapped_command`] builds for `cmd` and `env`, as a
/// log line may show it: `$PATH` for the PATH value and
/// `KEY=<redacted>` for each variable, so the log keeps the command's shape
/// and the variables' names but never a value.
pub fn env_wrapped_command_for_logging(cmd: &str, env: Option<&[(&str, &str)]>) -> String {
    render_env_wrapped_command(cmd, "$PATH", env, true)
}

/// `env PATH=<path> KEY=VALUE ... bash -c '<cmd>'`, with every `VALUE`
/// replaced by [`REDACTED`] when `redact_values` is set.
fn render_env_wrapped_command(
    cmd: &str,
    path: &str,
    env: Option<&[(&str, &str)]>,
    redact_values: bool,
) -> String {
    // Build the env command with PATH and any additional environment variables
    let mut env_vars = vec![format!("PATH={path}")];
    for (key, value) in env.unwrap_or_default() {
        let value = if redact_values { REDACTED } else { value };
        env_vars.push(format!("{key}={value}"));
    }
    format!("env {} bash -c '{}'", env_vars.join(" "), cmd)
}

/// What a value withheld from a log line is shown as.
pub(crate) const REDACTED: &str = "<redacted>";

/// `value` as one word of a POSIX shell command line.
///
/// The value is enclosed in single quotes, inside which every character is
/// taken literally — `$`, `` ` ``, `\`, `"`, a newline and all the rest —
/// except `'` itself, which no quoting can contain; each `'` of the value is
/// therefore written as `'\''` (end the quoting, a backslash-escaped quote,
/// start the quoting again). See POSIX "Shell Command Language" 2.2.2
/// "Single-Quotes" and 2.2.1 "Escape Character (Backslash)":
/// <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_02_02>.
///
/// This is the one function this crate quotes data for a shell with (the
/// pane launchers of `crate::pane_env`); data must never be pasted into shell
/// text any other way. A value with a NUL byte cannot be represented (no
/// shell can hold one); callers reject such values first.
pub(crate) fn shell_single_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for c in value.chars() {
        if c == '\'' {
            quoted.push_str(r"'\''");
        } else {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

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

/// Replace an `env PATH=... bash ...` argument's PATH value with `$PATH`.
fn replace_path_value(arg: &str) -> String {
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

/// Sanitize command arguments for logging.
///
/// * The value of every environment assignment a multiplexer CLI is given
///   (`-e KEY=VALUE`, `--env KEY=VALUE`, `--env=KEY=VALUE`, see
///   [`ENV_ASSIGNMENT_FLAGS`]) becomes `KEY=<redacted>`: it is a pane's
///   environment, which carries credentials, and the log must not (see
///   `ah_mux_core::RedactedEnv`). The names stay: they are diagnostic. Only
///   an argument that is an assignment is redacted, so a flag of another
///   program with the same spelling (`screen -e ^Aa`) still logs as it is.
/// * The actual PATH value of an `env PATH=... bash -c '...'` argument
///   becomes a `$PATH` placeholder, for cleaner logging; the structure of the
///   command is preserved for debugging.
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
            _ => sanitized.push(replace_path_value(arg)),
        }
    }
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

    /// `shell_single_quote` gives the documented spelling, and `sh` reads
    /// each quoted word back as exactly the original value.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn shell_single_quote_round_trips_through_sh() {
        assert_eq!(shell_single_quote(""), "''");
        assert_eq!(shell_single_quote("plain"), "'plain'");
        assert_eq!(shell_single_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_single_quote("''"), r"''\'''\'''");
        for value in [
            "",
            "it's",
            "'",
            "$(id) `id` ${HOME} $HOME",
            "\"double\" \\ back",
            "line one\nline two\n",
            "tab\there",
            "*?[a-z] ~ ; & | < > ( ) { } # !",
            "unicode ü ✓",
        ] {
            let output = ah_process_output::ReliableOutput::reliable_output(
                std::process::Command::new("sh")
                    .arg("-c")
                    .arg(format!("printf '%s' {}", shell_single_quote(value))),
            )
            .expect("run sh");
            assert!(output.status.success(), "sh failed for {value:?}");
            assert_eq!(String::from_utf8_lossy(&output.stdout), value);
        }
    }

    /// Test basic command wrapping with PATH
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_basic() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let escaped_path = original_path.replace(' ', "\\ ");

        let cmd = "echo hello";
        let wrapped = build_env_wrapped_command(cmd, None);

        assert!(
            wrapped.contains(&escaped_path),
            "Wrapped command should contain PATH"
        );
        assert!(
            wrapped.contains("bash -c"),
            "Wrapped command should use bash -c"
        );
        assert!(
            wrapped.contains(cmd),
            "Wrapped command should contain original command"
        );

        let expected_format = format!("env PATH={} bash -c '{}'", escaped_path, cmd);
        assert_eq!(wrapped, expected_format);
    }

    /// Test command wrapping with environment variables
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_with_env() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let escaped_path = original_path.replace(' ', "\\ ");

        let cmd = "echo $MY_VAR";
        let env_vars = [("MY_VAR", "test_value"), ("ANOTHER", "value2")];
        let wrapped = build_env_wrapped_command(cmd, Some(&env_vars));

        assert!(
            wrapped.contains(&escaped_path),
            "Wrapped command should contain PATH"
        );
        assert!(
            wrapped.contains("MY_VAR=test_value"),
            "Wrapped command should contain MY_VAR"
        );
        assert!(
            wrapped.contains("ANOTHER=value2"),
            "Wrapped command should contain ANOTHER"
        );
        assert!(
            wrapped.contains("bash -c"),
            "Wrapped command should use bash -c"
        );
        assert!(
            wrapped.contains(cmd),
            "Wrapped command should contain original command"
        );

        let expected_format = format!(
            "env PATH={} MY_VAR=test_value ANOTHER=value2 bash -c '{}'",
            escaped_path, cmd
        );
        assert_eq!(wrapped, expected_format);
    }

    /// Test command wrapping with empty environment variables slice
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_empty_env() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let escaped_path = original_path.replace(' ', "\\ ");

        let cmd = "ls -la";
        let wrapped = build_env_wrapped_command(cmd, Some(&[]));

        // Should behave the same as None
        let expected = format!("env PATH={} bash -c '{}'", escaped_path, cmd);
        assert_eq!(wrapped, expected);
    }

    /// Test command wrapping with special characters
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_special_chars() {
        let cmd = "echo 'hello world' && ls -la";
        let wrapped = build_env_wrapped_command(cmd, None);

        assert!(
            wrapped.contains(cmd),
            "Should preserve command with special characters"
        );
        assert!(
            wrapped.starts_with("env PATH="),
            "Should start with env PATH="
        );
        assert!(wrapped.contains("bash -c"), "Should use bash -c wrapper");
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

    /// The log rendering of an env-wrapped command keeps its shape and the
    /// variables' names, never a value.
    #[test]
    #[serial_test::parallel(env)]
    fn env_wrapped_command_for_logging_redacts_values() {
        let env = [("SECRET_TOKEN", "xyz123"), ("AH_DIR", "/tmp/ah")];
        assert_eq!(
            env_wrapped_command_for_logging("echo hi", Some(&env)),
            "env PATH=$PATH SECRET_TOKEN=<redacted> AH_DIR=<redacted> bash -c 'echo hi'"
        );
        assert_eq!(
            env_wrapped_command_for_logging("echo hi", None),
            "env PATH=$PATH bash -c 'echo hi'"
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
            });

        assert!(
            wrapped.contains("SECRET_TOKEN=xyz123 bash -c"),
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
