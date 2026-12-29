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
pub const VERSION_PROBE_TIMEOUT: Duration = ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT;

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

    /// The binary was not run because running it would start a desktop GUI
    /// (the ZCode desktop app, `crate::zcode_probe`).
    #[error("`{}` was not run: {reason}", .binary.display())]
    Refused { binary: PathBuf, reason: String },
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
/// counterpart is [`ah_proc_contain::bounded_output::output_within`]; this
/// is [`ah_proc_contain::bounded_output::output_within_async`].
pub(crate) async fn bounded_probe_output(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<std::process::Output, BoundedOutputError> {
    // Run under a server, the probe is the server's child: it gets none of the
    // server's secrets (`ah_proc_contain::server_secrets`), and keeps the rest.
    ah_proc_contain::server_secrets::scrub_tokio(&mut command);
    // A probe of Cursor CLI's name gets none of Cursor's credentials either:
    // the program behind that name may be another one
    // (`crate::cursor_identity`).
    crate::cursor_identity::clean_probe_of_cursor_cli(&mut command);
    ah_proc_contain::bounded_output::output_within_async(command, timeout).await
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
    // Once per binary in this process and on this host
    // (`crate::version_probe_cache`, RA-M8).
    let output = crate::version_probe_cache::cached_output(command, |command| {
        bounded_probe_output(command, timeout)
    })
    .await;
    output.map_err(|error| match error {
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
        // A version probe sets no output limit; answered all the same.
        BoundedOutputError::OutputTooLarge(limit) => AgentError::VersionDetectionFailed(format!(
            "`{binary} --version` printed more than {limit} bytes; the probe was ended"
        )),
    })
}

/// The version `binary --version` reports, bounded by `timeout`.
///
/// The output is read from stdout, then stderr (some wrappers print there).
/// A non-zero exit, no version in the output, a spawn failure or a timeout is
/// an error; nothing is guessed.
pub async fn version_of(binary: &Path, timeout: Duration) -> Result<String, VersionProbeError> {
    // A `zcode` may be the ZCode desktop app, which opens its window for any
    // argument (`crate::zcode_probe`); it is inspected, not run.
    if is_zcode_executable(binary) {
        if let Err(reason) = crate::zcode_probe::check_probe_target(binary) {
            return Err(VersionProbeError::Refused {
                binary: binary.to_path_buf(),
                reason,
            });
        }
    }
    let mut command = crate::binary_resolver::agent_command(&binary.to_string_lossy());
    // An npm shim is started as `node <entry>`: whether it runs Cursor CLI
    // goes by its own name.
    crate::cursor_identity::clean_probe_of_program_named(&mut command, binary);
    command.arg("--version");
    let output = match crate::version_probe_cache::cached_output(command, |command| {
        bounded_probe_output(command, timeout)
    })
    .await
    {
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
        // A version probe sets no output limit; answered all the same.
        Err(error @ BoundedOutputError::OutputTooLarge(_)) => {
            return Err(VersionProbeError::Failed {
                binary: binary.to_path_buf(),
                status: error.to_string(),
                output: String::new(),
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

/// Whether `binary` is named `zcode` (`zcode.exe`, `zcode.cmd`, … on Windows).
fn is_zcode_executable(binary: &Path) -> bool {
    binary
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case(crate::zcode_probe::ZCODE_EXECUTABLE_NAME))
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

    /// A version probe is the server's child when a server runs it: a real
    /// `--version` stand-in that reports its environment inherits none of the
    /// server's secrets planted here, through either probe path (an adapter's
    /// and the binary resolver's), and keeps a name that is not one. Runs in a
    /// process of its own (nextest), so the planted values reach no other test.
    #[cfg(unix)]
    #[serial_test::serial(env)]
    #[test]
    fn a_version_probe_inherits_no_server_secret() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("env.txt");
        let binary = dir.path().join("reporting-agent");
        ah_test_process_tree::write_executable(
            &binary,
            format!(
                "#!/bin/sh\nenv >> '{}'\necho 'reporting-agent 1.2.3'\n",
                report.display()
            ),
        )
        .expect("write stand-in");
        warm_up(&binary);
        let _ = std::fs::remove_file(&report);
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
            std::env::set_var("AH_SHIELD_SECRET", "planted-shield");
            std::env::set_var("AH_SESSION_ID", "kept-session");
        }
        let mut command = tokio::process::Command::new(&binary);
        command.arg("--version");
        let output = block_on(detect_version_output(command, &binary.to_string_lossy())).unwrap();
        assert!(output.status.success());
        let adapters = std::fs::read_to_string(&report).unwrap();
        std::fs::remove_file(&report).unwrap();
        assert_eq!(
            crate::binary_resolver::read_semver_triplet_within(&binary, Duration::from_secs(30)),
            Some((1, 2, 3))
        );
        let resolver = std::fs::read_to_string(&report).unwrap();
        unsafe {
            std::env::remove_var("AH_VAULT_PASSPHRASE");
            std::env::remove_var("AH_SHIELD_SECRET");
            std::env::remove_var("AH_SESSION_ID");
        }
        for seen in [&adapters, &resolver] {
            assert!(
                seen.contains("AH_SESSION_ID=kept-session"),
                "vacuity: {seen}"
            );
            assert!(!seen.contains("planted"), "{seen}");
        }
    }

    /// A `--version` stand-in that starts a payload, records its PID and
    /// waits on it forever — the shape of an npm shim whose payload hangs.
    /// Any other invocation exits at once.
    fn hung_binary(dir: &Path) -> (PathBuf, PathBuf) {
        let pid_file = dir.join("payload.pid");
        let binary = dir.join("hung-agent");
        ah_test_process_tree::write_executable(
            &binary,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  sleep 600 &\n  echo $! > '{}'\n  wait\nfi\nexit 0\n",
                pid_file.display()
            ),
        )
        .expect("write stand-in");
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

    /// How many fresh stand-ins a hung-probe test runs before it gives up on
    /// one recording its payload in time.
    const PAYLOAD_ATTEMPTS: usize = 5;

    /// Run `probe` against fresh [`hung_binary`] stand-ins until one got to
    /// start and record its payload before the probe killed it, and return
    /// that payload's pid file (with the directory holding it).
    ///
    /// The probes use a short limit (500 ms). On a loaded host the stand-in's
    /// shell can still be starting when that limit kills it, before it has
    /// started a payload, and the pid file is then never written. Such an
    /// attempt says nothing about the payload, so another stand-in is tried;
    /// every attempt still makes all of `probe`'s assertions.
    fn probe_until_the_payload_is_recorded(
        mut probe: impl FnMut(&Path),
    ) -> (tempfile::TempDir, PathBuf) {
        for _ in 0..PAYLOAD_ATTEMPTS {
            let dir = tempfile::tempdir().expect("tempdir");
            let (binary, pid_file) = hung_binary(dir.path());
            probe(&binary);
            let recorded = std::fs::read_to_string(&pid_file)
                .is_ok_and(|text| text.trim().parse::<i32>().is_ok());
            if recorded {
                return (dir, pid_file);
            }
        }
        panic!("in {PAYLOAD_ATTEMPTS} attempts the probe never let the stand-in start its payload");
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
        let (_dir, pid_file) = probe_until_the_payload_is_recorded(|binary| {
            let binary_text = binary.to_string_lossy().into_owned();
            let mut command = tokio::process::Command::new(binary);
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
        });
        assert_payload_killed(&pid_file);
    }

    /// A caller that abandons the probe before its own limit (a shorter
    /// timeout of its own, an aborted task) does not leave the binary or its
    /// payload running.
    #[serial_test::parallel(env)]
    #[test]
    fn an_abandoned_probe_is_killed_with_its_payload() {
        let (_dir, pid_file) = probe_until_the_payload_is_recorded(|binary| {
            let binary_text = binary.to_string_lossy().into_owned();
            let mut command = tokio::process::Command::new(binary);
            command.arg("--version");

            let abandoned = block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(500),
                    detect_version_output_within(command, &binary_text, Duration::from_secs(600)),
                )
                .await
            });

            assert!(abandoned.is_err(), "the probe never answers: {abandoned:?}");
        });
        assert_payload_killed(&pid_file);
    }

    /// The session-stamping probe reports a timeout for the binary.
    #[serial_test::parallel(env)]
    #[test]
    fn a_hung_installed_version_probe_times_out() {
        let (_dir, pid_file) = probe_until_the_payload_is_recorded(|binary| {
            let error = version_of_blocking(binary, Duration::from_millis(500))
                .expect_err("the probe never answers");

            assert!(
                matches!(&error, VersionProbeError::TimedOut { binary: probed, .. } if probed == binary),
                "got {error:?}"
            );
        });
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
