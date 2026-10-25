// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version of the installed `codex`, which a converted or forked Codex
//! session records as `session_meta.cli_version`
//! (`specs/Native-Session-Migration.md` R5).
//!
//! There is no placeholder version. A conversion asks the first `codex` on
//! `PATH` ([`installed_codex_version`]): the one the printed
//! `codex resume <id>` command runs. A time-travel fork whose source session
//! records no `cli_version` asks the binary the fork launches
//! ([`launch_codex_version_blocking`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::installed_version as probe;

/// How long `codex --version` may take ([`probe::VERSION_PROBE_TIMEOUT`]).
pub const CODEX_VERSION_PROBE_TIMEOUT: Duration = probe::VERSION_PROBE_TIMEOUT;

/// Why the installed Codex version could not be determined.
pub type CodexVersionError = probe::VersionProbeError;

/// The version in `codex --version` output, e.g. `0.130.0` from
/// `codex-cli 0.130.0` ([`probe::parse_version`]).
pub fn parse_codex_version(output: &str) -> Option<String> {
    probe::parse_version(output)
}

/// The first `codex` on `PATH`.
pub fn codex_on_path() -> Result<PathBuf, CodexVersionError> {
    probe::program_on_path("codex")
}

/// The version `binary --version` reports, bounded by `timeout`
/// ([`probe::version_of`]); nothing is guessed.
pub async fn codex_version_of(
    binary: &Path,
    timeout: Duration,
) -> Result<String, CodexVersionError> {
    probe::version_of(binary, timeout).await
}

/// The installed Codex: the first `codex` on `PATH` and the version it
/// reports.
pub async fn installed_codex_version() -> Result<(PathBuf, String), CodexVersionError> {
    let binary = codex_on_path()?;
    let version = codex_version_of(&binary, CODEX_VERSION_PROBE_TIMEOUT).await?;
    Ok((binary, version))
}

/// The Codex binary an Agent Harbor launch runs: what `CodexAgent` resolves
/// (`AH_CODEX_BINARY`, then a user-local install, then `PATH`). A time-travel
/// fork is resumed by this binary, so a fork whose source records no
/// `cli_version` is stamped with its version
/// ([`super::CodexSessionWriter::for_forks`]).
pub fn launch_codex_binary() -> Result<PathBuf, CodexVersionError> {
    probe::launch_binary("codex", "AH_CODEX_BINARY")
}

/// The Codex a launch runs ([`launch_codex_binary`]) and the version it
/// reports, probed synchronously ([`probe::version_of_blocking`]).
pub fn launch_codex_version_blocking() -> Result<(PathBuf, String), CodexVersionError> {
    let binary = launch_codex_binary()?;
    let version = probe::version_of_blocking(&binary, CODEX_VERSION_PROBE_TIMEOUT)?;
    Ok((binary, version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn parses_the_shapes_codex_prints() {
        assert_eq!(
            parse_codex_version("codex-cli 0.130.0\n").as_deref(),
            Some("0.130.0")
        );
        assert_eq!(
            parse_codex_version("codex-cli 0.131.0-alpha.2").as_deref(),
            Some("0.131.0-alpha.2")
        );
        assert_eq!(parse_codex_version("codex-cli"), None);
    }

    // A stand-in `codex` script: unit tests must not run the operator's real
    // binary; this exercises how its `--version` output is interpreted.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn probes_a_stand_in_codex() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("temp dir");
        let codex = temp.path().join("codex");
        std::fs::write(&codex, "#!/bin/sh\necho 'codex-cli 0.199.0'\n").expect("write script");
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(
            codex_version_of(&codex, CODEX_VERSION_PROBE_TIMEOUT).await.expect("version"),
            "0.199.0"
        );
        assert_eq!(
            probe::version_of_blocking(&codex, CODEX_VERSION_PROBE_TIMEOUT).expect("version"),
            "0.199.0"
        );
    }
}
