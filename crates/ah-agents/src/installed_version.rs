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

use regex::Regex;

/// How long `<binary> --version` may take. A native build answers in
/// milliseconds and an npm install in a second or two on a cold cache; past
/// this the probe is abandoned (and the child killed) with an error.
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

/// The version `binary --version` reports, bounded by `timeout`.
///
/// The output is read from stdout, then stderr (some wrappers print there).
/// A non-zero exit, no version in the output, a spawn failure or a timeout is
/// an error; nothing is guessed.
pub async fn version_of(binary: &Path, timeout: Duration) -> Result<String, VersionProbeError> {
    let mut command = crate::binary_resolver::agent_command(&binary.to_string_lossy());
    command.arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(source)) => {
            return Err(VersionProbeError::Spawn {
                binary: binary.to_path_buf(),
                source,
            });
        }
        Err(_) => {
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
