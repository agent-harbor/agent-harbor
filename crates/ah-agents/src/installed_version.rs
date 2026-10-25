// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Asking an installed agent CLI for its version (`<binary> --version`).
//!
//! A converted or forked session whose format records the agent's version
//! (Claude Code's per-entry `version`, Codex's `session_meta.cli_version`) is
//! stamped with the version of the binary that will resume it, never a
//! placeholder (`specs/Native-Session-Migration.md` R5, trap T10). This module
//! is the agent-neutral probe; [`crate::claude_code::installed_version`] and
//! [`crate::codex_session::installed_version`] name the binaries.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use ah_proc_contain::bounded_output::BoundedOutputError;
use regex::Regex;

/// How long `<binary> --version` may take. A native build answers in
/// milliseconds and an npm install in a second or two on a cold cache; past
/// this the probe is abandoned (and the child, with its process group,
/// killed) with an error.
pub const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Why an installed agent's version could not be determined.
#[derive(Debug, thiserror::Error)]
pub enum VersionProbeError {
    #[error("`{program}` was not found on PATH")]
    NotFound { program: &'static str },

    #[error("failed to run `{} --version`: {source}", .binary.display())]
    Spawn {
        binary: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("`{} --version` did not answer within {}s", .binary.display(), .timeout.as_secs())]
    TimedOut { binary: PathBuf, timeout: Duration },

    #[error("`{} --version` failed ({status}){}", .binary.display(), output_note(.output))]
    Failed {
        binary: PathBuf,
        status: String,
        output: String,
    },

    #[error("`{} --version` printed no version{}", .binary.display(), output_note(.output))]
    Unparseable { binary: PathBuf, output: String },
}

fn output_note(output: &str) -> String {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        // Keep the message one readable line.
        let first: String = trimmed.lines().next().unwrap_or_default().chars().take(200).collect();
        format!(": {first}")
    }
}

/// A version number in `--version` output: `X.Y.Z`, optionally with a SemVer
/// pre-release and build suffix, not glued to a longer dotted number (a
/// sentence-ending period is allowed).
fn version_regex() -> &'static Regex {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    VERSION.get_or_init(|| {
        Regex::new(
            r"(?:^|[^0-9A-Za-z.])v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?(?:\+[0-9A-Za-z][0-9A-Za-z.-]*)?)\.?(?:$|[^0-9A-Za-z.])",
        )
        .expect("static version regex compiles")
    })
}

/// The version in `--version` output, e.g. `2.1.5` from
/// `2.1.5 (Claude Code)` or `0.130.0` from `codex-cli 0.130.0`. The first line
/// that carries a version wins, so a warning printed before it does not
/// matter. `None` when no line carries one.
pub fn parse_version(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| version_regex().captures(line.trim()).map(|caps| caps[1].to_string()))
}

/// The first `program` on `PATH`.
pub fn program_on_path(program: &'static str) -> Result<PathBuf, VersionProbeError> {
    which::which(program).map_err(|_| VersionProbeError::NotFound { program })
}

/// The binary an Agent Harbor launch of `program` runs: `override_env_var`,
/// then a user-local install such as `~/.local/bin/<program>`, then `PATH`
/// ([`crate::binary_resolver`]).
pub fn launch_binary(
    program: &'static str,
    override_env_var: &str,
) -> Result<PathBuf, VersionProbeError> {
    let resolved = crate::binary_resolver::resolve_preferred_binary(program, override_env_var);
    match resolved.source {
        crate::binary_resolver::ResolvedBinarySource::Fallback => {
            Err(VersionProbeError::NotFound { program })
        }
        _ => Ok(PathBuf::from(resolved.path)),
    }
}

/// Run a prepared `--version` probe, bounded by `timeout`.
///
/// The probe runs with stdin from `/dev/null` and, on Unix, as the leader of a
/// process group of its own. One that does not exit and close its output in
/// time is killed — the whole group, so an npm or shell shim's payload dies
/// with it — and reaped. Every `--version` probe in this crate goes through
/// here: an unbounded one hung every launch that resolved a binary whose
/// `--version` never answers.
///
/// The same kill happens when the caller abandons the future early (its own,
/// shorter timeout, or an aborted task: the server's session teardown aborts
/// a recording's probe and expects the binary gone). The synchronous
/// counterpart is [`ah_proc_contain::bounded_output::output_within`].
pub(crate) async fn bounded_probe_output(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, BoundedOutputError> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let probe = async move {
        let mut child = command.spawn().map_err(BoundedOutputError::Spawn)?;
        // Declared after `child`, so on an early drop it fires first, while
        // the leader is still unreaped and its PID still names the group.
        #[cfg(unix)]
        let mut group = ProbeGroupKill(child.id());
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // The pipes first: a shim that exits while its payload keeps them
        // open is still waited on (and so still bounded).
        let (stdout, stderr) = tokio::join!(read_to_end(stdout), read_to_end(stderr));
        let status = child.wait().await.map_err(BoundedOutputError::Wait)?;
        // Reaped: the PID may be recycled from here on.
        #[cfg(unix)]
        group.0.take();
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    };
    tokio::time::timeout(timeout, probe)
        .await
        .unwrap_or(Err(BoundedOutputError::TimedOut(timeout)))
}

/// `SIGKILL`s the probe's process group when dropped while it holds the
/// leader's PID, i.e. before the leader was reaped.
#[cfg(unix)]
struct ProbeGroupKill(Option<u32>);

#[cfg(unix)]
impl Drop for ProbeGroupKill {
    fn drop(&mut self) {
        let Some(leader) = self.0.and_then(|pid| libc::pid_t::try_from(pid).ok()) else {
            return;
        };
        if leader > 1 {
            // SAFETY: `leader` is this process's unreaped child (the guard is
            // disarmed right after the reap) and the leader of the group it
            // was spawned into, so the ID names no other group. A group whose
            // members all exited answers ESRCH (Linux) or EPERM (Darwin).
            unsafe {
                libc::kill(-leader, libc::SIGKILL);
            }
        }
    }
}

async fn read_to_end<R: tokio::io::AsyncRead + Unpin>(stream: Option<R>) -> Vec<u8> {
    use tokio::io::AsyncReadExt as _;
    let mut buffer = Vec::new();
    if let Some(mut stream) = stream {
        // A read error ends the stream; whatever arrived is kept.
        let _ = stream.read_to_end(&mut buffer).await;
    }
    buffer
}

/// [`bounded_probe_output`] with [`VERSION_PROBE_TIMEOUT`], its failures
/// mapped to the [`crate::traits::AgentError`] an adapter's `detect_version`
/// returns. `binary` names the probed binary in the error.
///
/// A probe that times out is an error naming the binary and the limit — never
/// a version guessed or silently skipped.
pub(crate) async fn detect_version_output(
    command: tokio::process::Command,
    binary: &str,
) -> crate::traits::AgentResult<std::process::Output> {
    detect_version_output_within(command, binary, VERSION_PROBE_TIMEOUT).await
}

/// [`detect_version_output`] with an explicit limit.
pub(crate) async fn detect_version_output_within(
    command: tokio::process::Command,
    binary: &str,
    timeout: Duration,
) -> crate::traits::AgentResult<std::process::Output> {
    use crate::traits::AgentError;
    bounded_probe_output(command, timeout).await.map_err(|error| match error {
        BoundedOutputError::Spawn(source) if source.kind() == std::io::ErrorKind::NotFound => {
            AgentError::AgentNotFound(binary.to_string())
        }
        BoundedOutputError::Spawn(source) => AgentError::VersionDetectionFailed(format!(
            "Failed to execute version command: {source}"
        )),
        BoundedOutputError::TimedOut(limit) => AgentError::VersionDetectionFailed(format!(
            "`{binary} --version` did not answer within {}s; the probe was killed",
            limit.as_secs_f64()
        )),
        BoundedOutputError::Wait(source) => AgentError::VersionDetectionFailed(format!(
            "failed to wait for `{binary} --version`: {source}"
        )),
    })
}

/// The version `binary --version` reports, bounded by `timeout`.
///
/// The output is read from stdout, then stderr (some wrappers print there).
/// A non-zero exit, no version in the output, a spawn failure or a timeout is
/// an error; nothing is guessed.
pub async fn version_of(binary: &Path, timeout: Duration) -> Result<String, VersionProbeError> {
    let mut command = crate::binary_resolver::agent_command(&binary.to_string_lossy());
    command.arg("--version");
    let output = match bounded_probe_output(command, timeout).await {
        Ok(output) => output,
        Err(BoundedOutputError::Spawn(source) | BoundedOutputError::Wait(source)) => {
            return Err(VersionProbeError::Spawn {
                binary: binary.to_path_buf(),
                source,
            });
        }
        Err(BoundedOutputError::TimedOut(_)) => {
            return Err(VersionProbeError::TimedOut {
                binary: binary.to_path_buf(),
                timeout,
            });
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    if !output.status.success() {
        return Err(VersionProbeError::Failed {
            binary: binary.to_path_buf(),
            status: output.status.to_string(),
            output: combined,
        });
    }
    parse_version(&stdout).or_else(|| parse_version(&stderr)).ok_or_else(|| {
        VersionProbeError::Unparseable {
            binary: binary.to_path_buf(),
            output: combined,
        }
    })
}

/// [`version_of`] for synchronous callers such as a session writer.
///
/// The probe runs on a private single-threaded runtime in its own thread, so
/// it is safe to call from inside an async runtime (where blocking on that
/// runtime would panic) as well as outside one. It blocks the calling thread
/// for at most `timeout` plus process teardown.
pub fn version_of_blocking(binary: &Path, timeout: Duration) -> Result<String, VersionProbeError> {
    let binary = binary.to_path_buf();
    let spawn_error = |source| VersionProbeError::Spawn {
        binary: binary.clone(),
        source,
    };
    let probe_binary = binary.clone();
    std::thread::Builder::new()
        .name("agent-version-probe".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            Ok(runtime.block_on(version_of(&probe_binary, timeout)))
        })
        .map_err(spawn_error)?
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("the --version probe thread panicked")))
        .map_err(spawn_error)?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A `--version` stand-in that starts a payload, records its PID and
    /// waits on it forever — the shape of an npm shim whose payload hangs.
    /// Any other invocation exits at once.
    fn hung_binary(dir: &Path) -> (PathBuf, PathBuf) {
        let pid_file = dir.join("payload.pid");
        let binary = dir.join("hung-agent");
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  sleep 600 &\n  echo $! > '{}'\n  wait\nfi\nexit 0\n",
                pid_file.display()
            ),
        )
        .expect("write stand-in");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        warm_up(&binary);
        (binary, pid_file)
    }

    /// Run a freshly written stand-in once, so the first-exec cost of a new
    /// file (macOS scans it before it runs, which can take longer than the
    /// short probe limits these tests use) is not charged to the probe.
    fn warm_up(binary: &Path) {
        let status = std::process::Command::new(binary)
            .arg("warm-up")
            .stdin(std::process::Stdio::null())
            .status()
            .expect("run the stand-in once");
        assert!(
            status.success(),
            "the stand-in's warm-up run failed: {status}"
        );
    }

    /// Drive `future` on a private current-thread runtime (an async
    /// `serial_test` test needs an unwind-safe future, which one holding a
    /// `tokio::process::Command` is not).
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    fn assert_payload_killed(pid_file: &Path) {
        let pid: i32 = std::fs::read_to_string(pid_file)
            .expect("the stand-in recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks for the process's existence.
        while unsafe { libc::kill(pid, 0) } == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: as above.
        assert!(
            unsafe { libc::kill(pid, 0) } != 0,
            "the payload {pid} outlived the probe"
        );
    }

    /// An adapter's `detect_version` probe of a binary that never answers
    /// returns at its limit with an error naming the binary, and the probe's
    /// payload is killed with it.
    #[serial_test::parallel(env)]
    #[test]
    fn a_hung_detect_version_probe_is_a_bounded_error_naming_the_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (binary, pid_file) = hung_binary(dir.path());
        let binary_text = binary.to_string_lossy().into_owned();
        let mut command = tokio::process::Command::new(&binary);
        command.arg("--version");

        let started = std::time::Instant::now();
        let error = block_on(detect_version_output_within(
            command,
            &binary_text,
            Duration::from_millis(500),
        ))
        .expect_err("the probe never answers");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(10),
            "the probe took {elapsed:?}"
        );
        let message = error.to_string();
        assert!(
            matches!(error, crate::traits::AgentError::VersionDetectionFailed(_)),
            "got {error:?}"
        );
        assert!(
            message.contains(&binary_text),
            "the error must name the binary: {message}"
        );
        assert!(
            message.contains("did not answer"),
            "the error must say why: {message}"
        );
        assert_payload_killed(&pid_file);
    }

    /// A caller that abandons the probe before its own limit (a shorter
    /// timeout of its own, an aborted task) does not leave the binary or its
    /// payload running.
    #[serial_test::parallel(env)]
    #[test]
    fn an_abandoned_probe_is_killed_with_its_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (binary, pid_file) = hung_binary(dir.path());
        let binary_text = binary.to_string_lossy().into_owned();
        let mut command = tokio::process::Command::new(&binary);
        command.arg("--version");

        let abandoned = block_on(async {
            tokio::time::timeout(
                Duration::from_millis(500),
                detect_version_output_within(command, &binary_text, Duration::from_secs(600)),
            )
            .await
        });

        assert!(abandoned.is_err(), "the probe never answers: {abandoned:?}");
        assert_payload_killed(&pid_file);
    }

    /// The session-stamping probe reports a timeout for the binary.
    #[serial_test::parallel(env)]
    #[test]
    fn a_hung_installed_version_probe_times_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (binary, pid_file) = hung_binary(dir.path());

        let error = version_of_blocking(&binary, Duration::from_millis(500))
            .expect_err("the probe never answers");

        assert!(
            matches!(&error, VersionProbeError::TimedOut { binary: probed, .. } if probed == &binary),
            "got {error:?}"
        );
        assert_payload_killed(&pid_file);
    }

    /// A binary that does not exist is reported as not found by an adapter.
    #[serial_test::parallel(env)]
    #[test]
    fn a_missing_binary_is_agent_not_found() {
        let mut command = tokio::process::Command::new("/nonexistent/agent-harbor-agent");
        command.arg("--version");
        let error = block_on(detect_version_output(
            command,
            "/nonexistent/agent-harbor-agent",
        ))
        .expect_err("nothing to run");
        assert!(
            matches!(&error, crate::traits::AgentError::AgentNotFound(path) if path == "/nonexistent/agent-harbor-agent"),
            "got {error:?}"
        );
    }
}
