// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared utilities for terminal multiplexer implementations

use std::io::{Read, Write};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use ah_mux_core::MuxError;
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

/// `value` as one word of a POSIX shell command line.
pub(crate) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Whether `name` can stand unquoted in front of the `=` of an assignment:
/// `[A-Za-z_][A-Za-z0-9_]*`. A name cannot be quoted there, so another one is
/// an error.
pub(crate) fn check_variable_name(name: &str) -> Result<(), MuxError> {
    let starts_well = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    if starts_well && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Ok(());
    }
    Err(MuxError::ConfigurationError(format!(
        "invalid environment variable name {name:?}: expected [A-Za-z_][A-Za-z0-9_]*"
    )))
}

/// `NAME='value'` for a POSIX shell. Every adapter that writes a variable into
/// a command line or a script does it with this.
pub(crate) fn shell_assignment(name: &str, value: &str) -> Result<String, MuxError> {
    check_variable_name(name)?;
    Ok(format!("{name}={}", shell_single_quote(value)))
}

/// `cd` into `cwd` and what joins it to the command that follows; empty
/// without a directory.
pub(crate) fn cd_prefix(cwd: Option<&std::path::Path>) -> String {
    cwd.map(|cwd| format!("cd -- {} && ", shell_single_quote(&cwd.to_string_lossy())))
        .unwrap_or_default()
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
/// A shell command line that runs `cmd` in bash with PATH and the environment
/// variables set. `cmd` and every value are quoted, so whatever they contain
/// (quotes, spaces, newlines, `$`) reaches bash and the command unchanged. A
/// name that no shell assigns to is an error.
///
/// # Example
///
/// ```rust,ignore
/// use ah_mux::utils::build_env_wrapped_command;
///
/// let cmd = build_env_wrapped_command("echo hello", None)?;
/// // Returns: "env PATH='/usr/bin:...' bash -c 'echo hello'"
///
/// let cmd = build_env_wrapped_command("echo hello", Some(&[("MY_VAR", "value")]))?;
/// // Returns: "env PATH='/usr/bin:...' MY_VAR='value' bash -c 'echo hello'"
/// ```
#[instrument(skip(cmd, env))]
pub fn build_env_wrapped_command(
    cmd: &str,
    env: Option<&[(&str, &str)]>,
) -> Result<String, MuxError> {
    let path = std::env::var("PATH").unwrap_or_default();
    debug!("Wrapping command with PATH environment");

    // Build the env command with PATH and any additional environment variables
    let mut env_vars = vec![shell_assignment("PATH", &path)?];

    if let Some(env_slice) = env {
        if !env_slice.is_empty() {
            let names: Vec<&str> = env_slice.iter().map(|(name, _)| *name).collect();
            debug!("Adding environment variables: {:?}", names);
            for (k, v) in env_slice {
                env_vars.push(shell_assignment(k, v)?);
            }
        }
    }

    let env_string = env_vars.join(" ");
    debug!(
        "Wrapping command with environment: PATH + {} additional vars",
        env.map(|e| e.len()).unwrap_or(0)
    );

    Ok(format!(
        "env {} bash -c {}",
        env_string,
        shell_single_quote(cmd)
    ))
}

/// Command arguments as they may be logged: without the values of the
/// environment variables they carry.
///
/// - A value given with a flag (tmux's `-e NAME=value`, kitty's
///   `--env NAME=value`) is replaced, its name is kept.
/// - A command line of [`build_env_wrapped_command`] is replaced by
///   `env PATH=$PATH bash -c '...'`. The command in it can set variables of
///   its own (WezTerm's `export` lines), so none of it is kept.
pub fn sanitize_args_for_logging(args: &[&str]) -> Vec<String> {
    let mut follows_env_flag = false;
    args.iter()
        .map(|&arg| {
            if std::mem::replace(&mut follows_env_flag, matches!(arg, "-e" | "--env")) {
                if let Some((name, _)) = arg.split_once('=') {
                    return format!("{name}=<redacted>");
                }
            }
            if arg.starts_with("env ") && arg.contains("PATH=") {
                "env PATH=$PATH bash -c '...'".to_string()
            } else {
                arg.to_string()
            }
        })
        .collect()
}

/// The program and the arguments of `cmd` as they may be logged; see
/// [`sanitize_args_for_logging`].
pub fn sanitize_command_for_logging(cmd: &std::process::Command) -> String {
    let args: Vec<_> = cmd.get_args().map(|arg| arg.to_string_lossy()).collect();
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    format!(
        "{:?} {:?}",
        cmd.get_program().to_string_lossy(),
        sanitize_args_for_logging(&args)
    )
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

/// The NUL-terminated words `command_line` prints when bash runs it with only
/// the basic variables.
#[cfg(all(test, unix))]
pub(crate) fn words_printed_by(command_line: &str) -> Vec<String> {
    let mut bash = Command::new("bash");
    bash.args(["--noprofile", "--norc", "-c", command_line])
        .env_clear()
        .envs(crate::test_env::basic_environment::basic_variables());
    let output = command_output_with_timeout(bash, None, Duration::from_secs(60))
        .expect("run the command line in bash");
    assert!(output.status.success(), "{}: {command_line}", output.status);
    let printed = String::from_utf8(output.stdout).expect("UTF-8");
    let mut words: Vec<String> = printed.split('\0').map(str::to_owned).collect();
    assert!(
        words.pop().is_some_and(|rest| rest.is_empty()),
        "{} bytes that are not NUL-terminated words: {command_line}",
        printed.len()
    );
    words
}

/// Names for the tests of what this crate quotes, shared with the integration
/// tests.
#[cfg(all(test, unix))]
#[path = "../tests/common/odd_names.rs"]
pub(crate) mod odd_names;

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

    /// The wrapped command prints its environment and arguments through a real
    /// bash: PATH arrives as it is, and nothing else is added.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_basic() {
        let path = std::env::var("PATH").unwrap_or_default();
        let wrapped = build_env_wrapped_command(r#"printf '%s\0' "$PATH" "${MY_VAR-unset}""#, None)
            .expect("a valid name");

        assert!(wrapped.starts_with("env PATH="), "{wrapped}");
        assert_eq!(words_printed_by(&wrapped), [&*path, "unset"]);
    }

    /// Values reach the command whatever they contain.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_with_env() {
        let odd = "it's a \"b\"  $HOME `not-a-command` \\ *\nsecond line";
        let env_vars = [("MY_VAR", "test_value"), ("ODD", odd), ("EMPTY", "")];
        let wrapped = build_env_wrapped_command(
            r#"printf '%s\0' "$MY_VAR" "$ODD" "${EMPTY-unset}""#,
            Some(&env_vars),
        )
        .expect("a valid name");

        assert_eq!(words_printed_by(&wrapped), ["test_value", odd, ""]);
    }

    /// Only a name that a shell assigns to goes into a command line.
    #[test]
    #[serial_test::parallel(env)]
    fn names_that_no_shell_assigns_to_are_refused() {
        for name in ["A", "_", "_a1", "MY_VAR"] {
            let assignment = shell_assignment(name, "it's").expect(name);
            assert_eq!(assignment, format!("{name}='it'\\''s'"));
        }
        for name in [
            "", "1A", "A B", "A=B", "A-B", "A.B", "A;B", "A$(B)", "A\nB", "Ä",
        ] {
            for result in [
                shell_assignment(name, "value"),
                build_env_wrapped_command("true", Some(&[("FIRST", "1"), (name, "value")])),
            ] {
                let error = result.expect_err(name).to_string();
                assert!(error.contains(&format!("{name:?}")), "{error}");
                assert!(!error.contains("value"), "{error}");
            }
        }
    }

    /// An empty slice of variables is the same as none.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_empty_env() {
        let cmd = "printf '%s\\0' ran";
        let wrapped = build_env_wrapped_command(cmd, Some(&[])).expect("a valid name");

        assert_eq!(
            wrapped,
            build_env_wrapped_command(cmd, None).expect("a valid name")
        );
        assert_eq!(words_printed_by(&wrapped), ["ran"]);
    }

    /// A PATH with a space, a quote and a `$` stays one value, and the command
    /// has no other variable of the test's.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_build_env_wrapped_command_odd_path() {
        let _env = crate::test_env::EnvSnapshot::take();
        let path = format!(
            "{}:/opt/Program Files/it's $HOME",
            std::env::var("PATH").unwrap_or_default()
        );
        std::env::set_var("PATH", &path);
        crate::test_env::basic_environment::set_canary();
        let wrapped =
            build_env_wrapped_command(r#"printf '%s\0' "$PATH" "${AH_CANARY-unset}""#, None)
                .expect("a valid name");

        assert_eq!(words_printed_by(&wrapped), [&*path, "unset"]);
    }

    /// The command keeps its own quoting, a nested `sh -c '<script>'` of
    /// several lines included: what a workspace tool's pane runs.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_env_wrapped_command_special_chars() {
        let script = "printf '%s\\0' 'hello  world' \"it's\"\nprintf '%s\\0' \"$1\" && true\n";
        let cmd = format!("/bin/sh -c {} sh 'last one'", shell_single_quote(script));
        let wrapped = build_env_wrapped_command(&cmd, None).expect("a valid name");

        assert_eq!(
            words_printed_by(&wrapped),
            ["hello  world", "it's", "last one"]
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

    /// Variables are logged by name, however the command line carries them.
    #[test]
    #[serial_test::parallel(env)]
    fn sanitized_args_keep_names_and_drop_values() {
        let args = [
            "launch",
            "--env",
            "ONE=a b",
            "-e",
            "TWO=c=d",
            "env PATH=/bin THREE='e bash f' bash -c 'export FOUR=g; true'",
            "ONE=a b",
        ];
        assert_eq!(
            sanitize_args_for_logging(&args),
            [
                "launch",
                "--env",
                "ONE=<redacted>",
                "-e",
                "TWO=<redacted>",
                "env PATH=$PATH bash -c '...'",
                "ONE=a b",
            ]
        );
        let mut command = Command::new("kitty");
        command.args(&args[..3]);
        assert_eq!(
            sanitize_command_for_logging(&command),
            r#""kitty" ["launch", "--env", "ONE=<redacted>"]"#
        );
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
