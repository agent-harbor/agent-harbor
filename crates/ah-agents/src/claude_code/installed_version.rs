// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version of the installed `claude`, which a converted Claude Code
//! session is stamped with (`specs/Native-Session-Migration.md` R5, trap T10).
//!
//! Claude Code's transcript format is internal and changes between releases
//! (<https://code.claude.com/docs/en/sessions>), so a converted session
//! carries the version of the `claude` that will resume it rather than a
//! fixed placeholder. A conversion asks the first `claude` on `PATH`
//! ([`installed_claude_version`]): the one the printed `claude --resume <id>`
//! command runs. A time-travel fork whose source session records no version
//! asks the binary the fork launches ([`launch_claude_version_blocking`]).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;

/// How long `claude --version` may take. A native build answers in
/// milliseconds and an npm install in a second or two on a cold cache; past
/// this the probe is abandoned (and the child killed) with an error.
pub const CLAUDE_VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Why the installed Claude Code version could not be determined.
#[derive(Debug, thiserror::Error)]
pub enum ClaudeVersionError {
    #[error("`claude` was not found on PATH")]
    NotFound,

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

/// A version number in `claude --version` output: `X.Y.Z`, optionally with a
/// SemVer pre-release and build suffix, not glued to a longer dotted number
/// (a sentence-ending period is allowed).
fn version_regex() -> &'static Regex {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    VERSION.get_or_init(|| {
        Regex::new(
            r"(?:^|[^0-9A-Za-z.])v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?(?:\+[0-9A-Za-z][0-9A-Za-z.-]*)?)\.?(?:$|[^0-9A-Za-z.])",
        )
        .expect("static version regex compiles")
    })
}

/// The version in `claude --version` output, e.g. `2.1.5` from
/// `2.1.5 (Claude Code)`, `claude version 2.1.5` or `v2.1.5`. The first
/// line that carries a version wins, so a warning printed before it does not
/// matter. `None` when no line carries one.
pub fn parse_claude_version(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| version_regex().captures(line.trim()).map(|caps| caps[1].to_string()))
}

/// The first `claude` on `PATH`.
pub fn claude_on_path() -> Result<PathBuf, ClaudeVersionError> {
    which::which("claude").map_err(|_| ClaudeVersionError::NotFound)
}

/// The version `binary --version` reports, bounded by `timeout`.
///
/// The output is read from stdout, then stderr (some wrappers print there).
/// A non-zero exit, no version in the output, a spawn failure or a timeout is
/// an error; nothing is guessed.
pub async fn claude_version_of(
    binary: &Path,
    timeout: Duration,
) -> Result<String, ClaudeVersionError> {
    let mut command = crate::binary_resolver::agent_command(&binary.to_string_lossy());
    command.arg("--version").stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(source)) => {
            return Err(ClaudeVersionError::Spawn {
                binary: binary.to_path_buf(),
                source,
            });
        }
        Err(_) => {
            return Err(ClaudeVersionError::TimedOut {
                binary: binary.to_path_buf(),
                timeout,
            });
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    if !output.status.success() {
        return Err(ClaudeVersionError::Failed {
            binary: binary.to_path_buf(),
            status: output.status.to_string(),
            output: combined,
        });
    }
    parse_claude_version(&stdout)
        .or_else(|| parse_claude_version(&stderr))
        .ok_or_else(|| ClaudeVersionError::Unparseable {
            binary: binary.to_path_buf(),
            output: combined,
        })
}

/// The installed Claude Code: the first `claude` on `PATH` and the version it
/// reports.
pub async fn installed_claude_version() -> Result<(PathBuf, String), ClaudeVersionError> {
    let binary = claude_on_path()?;
    let version = claude_version_of(&binary, CLAUDE_VERSION_PROBE_TIMEOUT).await?;
    Ok((binary, version))
}

/// The Claude Code binary an Agent Harbor launch runs: what `ClaudeAgent`
/// resolves (`AH_CLAUDE_BINARY`, then a user-local install such as
/// `~/.local/bin/claude`, then `PATH`). A time-travel fork is resumed by this
/// binary, so a fork that has no version of its own is stamped with its
/// version ([`super::ClaudeCodeSessionWriter::for_forks`]).
///
/// The CLI's conversions ask [`claude_on_path`] instead, because the resume
/// command they print runs the first `claude` on `PATH`.
pub fn launch_claude_binary() -> Result<PathBuf, ClaudeVersionError> {
    let resolved = crate::binary_resolver::resolve_preferred_binary("claude", "AH_CLAUDE_BINARY");
    match resolved.source {
        crate::binary_resolver::ResolvedBinarySource::Fallback => Err(ClaudeVersionError::NotFound),
        _ => Ok(PathBuf::from(resolved.path)),
    }
}

/// [`claude_version_of`] for synchronous callers such as a session writer.
///
/// The probe runs on a private single-threaded runtime in its own thread, so
/// it is safe to call from inside an async runtime (where blocking on that
/// runtime would panic) as well as outside one. It blocks the calling thread
/// for at most `timeout` plus process teardown.
pub fn claude_version_of_blocking(
    binary: &Path,
    timeout: Duration,
) -> Result<String, ClaudeVersionError> {
    let binary = binary.to_path_buf();
    let spawn_error = |source| ClaudeVersionError::Spawn {
        binary: binary.clone(),
        source,
    };
    let probe_binary = binary.clone();
    std::thread::Builder::new()
        .name("claude-version-probe".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            Ok(runtime.block_on(claude_version_of(&probe_binary, timeout)))
        })
        .map_err(spawn_error)?
        .join()
        .unwrap_or_else(|_| {
            Err(std::io::Error::other(
                "the claude --version probe thread panicked",
            ))
        })
        .map_err(spawn_error)?
}

/// The Claude Code a launch runs ([`launch_claude_binary`]) and the version
/// it reports, probed synchronously ([`claude_version_of_blocking`]).
pub fn launch_claude_version_blocking() -> Result<(PathBuf, String), ClaudeVersionError> {
    let binary = launch_claude_binary()?;
    let version = claude_version_of_blocking(&binary, CLAUDE_VERSION_PROBE_TIMEOUT)?;
    Ok((binary, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_shapes_claude_prints() {
        assert_eq!(
            parse_claude_version("2.1.300 (Claude Code)\n").as_deref(),
            Some("2.1.300")
        );
        assert_eq!(
            parse_claude_version("claude version 2.0.15").as_deref(),
            Some("2.0.15")
        );
        assert_eq!(parse_claude_version("v2.1.5").as_deref(), Some("2.1.5"));
        assert_eq!(
            parse_claude_version("2.2.0-beta.1+build.7 (Claude Code)").as_deref(),
            Some("2.2.0-beta.1+build.7")
        );
        assert_eq!(
            parse_claude_version("Warning: config migrated\n2.1.9 (Claude Code)").as_deref(),
            Some("2.1.9"),
            "a warning line before the version is skipped"
        );
        assert_eq!(parse_claude_version("  2.1.9.  ").as_deref(), Some("2.1.9"));
    }

    #[test]
    fn refuses_output_without_a_version() {
        assert_eq!(parse_claude_version(""), None);
        assert_eq!(parse_claude_version("command not found"), None);
        assert_eq!(parse_claude_version("2.1"), None);
        // A four-part dotted number (an IP address) is not a version.
        assert_eq!(parse_claude_version("listening on 10.0.0.1"), None);
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    // Stand-in `claude` scripts: the real binary must not be run by unit
    // tests (it reads the operator's account state), and these exercise only
    // how its `--version` output and exit status are interpreted.
    #[cfg(unix)]
    #[tokio::test]
    async fn probes_and_reports_failures() {
        let temp = tempfile::tempdir().expect("temp dir");
        let ok = script(temp.path(), "ok", "echo '2.1.999 (Claude Code)'");
        assert_eq!(
            claude_version_of(&ok, CLAUDE_VERSION_PROBE_TIMEOUT).await.expect("version"),
            "2.1.999"
        );
        let on_stderr = script(temp.path(), "stderr", "echo '2.1.7' >&2");
        assert_eq!(
            claude_version_of(&on_stderr, CLAUDE_VERSION_PROBE_TIMEOUT)
                .await
                .expect("version"),
            "2.1.7"
        );
        let failing = script(temp.path(), "failing", "echo 'boom' >&2; exit 3");
        let err = claude_version_of(&failing, CLAUDE_VERSION_PROBE_TIMEOUT).await.unwrap_err();
        assert!(matches!(err, ClaudeVersionError::Failed { .. }), "{err}");
        assert!(err.to_string().contains("boom"), "{err}");
        let silent = script(temp.path(), "silent", "true");
        let err = claude_version_of(&silent, CLAUDE_VERSION_PROBE_TIMEOUT).await.unwrap_err();
        assert!(
            matches!(err, ClaudeVersionError::Unparseable { .. }),
            "{err}"
        );
        let hung = script(temp.path(), "hung", "exec sleep 30");
        let err = claude_version_of(&hung, Duration::from_millis(200)).await.unwrap_err();
        assert!(matches!(err, ClaudeVersionError::TimedOut { .. }), "{err}");
        let missing = temp.path().join("missing");
        let err = claude_version_of(&missing, CLAUDE_VERSION_PROBE_TIMEOUT).await.unwrap_err();
        assert!(matches!(err, ClaudeVersionError::Spawn { .. }), "{err}");
    }

    // The forker's writer probes synchronously, possibly from inside the
    // server's async runtime; the probe must work there (blocking on that
    // runtime would panic) and outside any runtime alike.
    #[cfg(unix)]
    #[test]
    fn the_blocking_probe_works_outside_a_runtime() {
        let temp = tempfile::tempdir().expect("temp dir");
        let ok = script(temp.path(), "ok", "echo '2.1.301 (Claude Code)'");
        assert_eq!(
            claude_version_of_blocking(&ok, CLAUDE_VERSION_PROBE_TIMEOUT).expect("version"),
            "2.1.301"
        );
        let failing = script(temp.path(), "failing", "exit 4");
        assert!(matches!(
            claude_version_of_blocking(&failing, CLAUDE_VERSION_PROBE_TIMEOUT),
            Err(ClaudeVersionError::Failed { .. })
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_blocking_probe_works_inside_a_runtime() {
        let temp = tempfile::tempdir().expect("temp dir");
        let ok = script(temp.path(), "ok", "echo 'claude version 2.1.302'");
        assert_eq!(
            claude_version_of_blocking(&ok, CLAUDE_VERSION_PROBE_TIMEOUT).expect("version"),
            "2.1.302"
        );
        let hung = script(temp.path(), "hung", "exec sleep 30");
        assert!(matches!(
            claude_version_of_blocking(&hung, Duration::from_millis(200)),
            Err(ClaudeVersionError::TimedOut { .. })
        ));
    }
}
