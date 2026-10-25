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
use std::time::Duration;

use crate::installed_version as probe;

/// How long `claude --version` may take ([`probe::VERSION_PROBE_TIMEOUT`]).
pub const CLAUDE_VERSION_PROBE_TIMEOUT: Duration = probe::VERSION_PROBE_TIMEOUT;

/// Why the installed Claude Code version could not be determined.
pub type ClaudeVersionError = probe::VersionProbeError;

/// The version in `claude --version` output, e.g. `2.1.5` from
/// `2.1.5 (Claude Code)`, `claude version 2.1.5` or `v2.1.5`
/// ([`probe::parse_version`]).
pub fn parse_claude_version(output: &str) -> Option<String> {
    probe::parse_version(output)
}

/// The first `claude` on `PATH`.
pub fn claude_on_path() -> Result<PathBuf, ClaudeVersionError> {
    probe::program_on_path("claude")
}

/// The version `binary --version` reports, bounded by `timeout`
/// ([`probe::version_of`]); nothing is guessed.
pub async fn claude_version_of(
    binary: &Path,
    timeout: Duration,
) -> Result<String, ClaudeVersionError> {
    probe::version_of(binary, timeout).await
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
    probe::launch_binary("claude", "AH_CLAUDE_BINARY")
}

/// [`claude_version_of`] for synchronous callers such as a session writer
/// ([`probe::version_of_blocking`]).
pub fn claude_version_of_blocking(
    binary: &Path,
    timeout: Duration,
) -> Result<String, ClaudeVersionError> {
    probe::version_of_blocking(binary, timeout)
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
