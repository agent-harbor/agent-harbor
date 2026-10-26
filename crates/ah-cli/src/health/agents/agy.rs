// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI health check implementation.

use crate::health::types::AgentHealthStatus;
use ah_agents::AgentExecutor;
use ah_agents::antigravity::{AgyCredentialLocation, AgyCredentialsNotFound, AntiGravityAgent};
use tracing::debug;

/// Get AntiGravity CLI health status.
pub async fn check_agy_health() -> Option<AgentHealthStatus> {
    debug!("Starting AntiGravity CLI health check");
    let agy_agent = ah_agents::antigravity();

    let (available, version, error) = match agy_agent.detect_version().await {
        Ok(version) => (true, Some(version.version), None),
        Err(err) => {
            debug!(error = %err, "AntiGravity CLI version detection failed");
            (false, None, Some(err.to_string()))
        }
    };

    // agy authenticates via a stored OAuth login only; it has no API-key env
    // surface (the binary contains no AGY_API_KEY). The login is located the
    // way `ah credentials import agy` resolves it (keyring, then the CLI token
    // file, then the login-stack token file) without reading the keyring
    // secret, which on macOS could raise a Keychain access dialog.
    let located = AntiGravityAgent::locate_system_credentials().await;
    let (authenticated, auth_method, auth_source) = agy_auth_report(&located);

    let mut status = AgentHealthStatus::new("AntiGravity CLI")
        .with_availability(available, version)
        .with_auth(authenticated, auth_method, auth_source);

    if let Some(error) = error {
        status = status.with_error(error);
    }

    if let Err(not_found) = &located {
        debug!(error = %not_found, "No AntiGravity login found");
        if available {
            status = status.with_note(format!(
                "Run `agy` once and sign in; agy keeps its login in the OS keyring and falls \
                 back to a token file. {not_found}"
            ));
        }
    }

    if !agy_package_available_in_devshell() {
        status = status.with_note(
            "`agy` is not available from this nixpkgs pin; use the devshell `agy-install-note` hook or a nixpkgs with pkgs.antigravity",
        );
    }

    Some(status)
}

/// The `(authenticated, auth_method, auth_source)` triple for a located login.
fn agy_auth_report(
    located: &Result<AgyCredentialLocation, AgyCredentialsNotFound>,
) -> (bool, Option<String>, Option<String>) {
    match located {
        Ok(location) => (
            true,
            Some("AntiGravity OAuth login".to_string()),
            Some(location.to_string()),
        ),
        Err(_) => (false, None, None),
    }
}

fn agy_package_available_in_devshell() -> bool {
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path).find(|dir| {
                let candidate = dir.join(if cfg!(windows) { "agy.exe" } else { "agy" });
                candidate.is_file()
            })
        })
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            #[allow(unused_unsafe)]
            unsafe {
                std::env::set_var(key, value);
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => {
                    #[allow(unused_unsafe)]
                    unsafe {
                        std::env::set_var(self.key, value);
                    }
                }
                None => {
                    #[allow(unused_unsafe)]
                    unsafe {
                        std::env::remove_var(self.key);
                    }
                }
            }
        }
    }

    /// Health reports the same locations the importer resolves:
    /// `GEMINI_DIR` relocates the CLI token file only.
    #[test]
    #[serial_test::serial(env)]
    fn agy_auth_locations_honour_gemini_dir() {
        let _env = crate::test_env::EnvSnapshot::take();
        let gemini_dir = tempfile::tempdir().expect("tempdir");
        let _guard = EnvGuard::set("GEMINI_DIR", gemini_dir.path());

        let locations = ah_agents::antigravity::AgyCredentialLocations::from_process_env();
        assert_eq!(
            locations.cli_token_file,
            Some(gemini_dir.path().join("antigravity-cli").join("antigravity-oauth-token"))
        );
        assert!(
            locations
                .jetski_token_file
                .as_ref()
                .is_none_or(|path| !path.starts_with(gemini_dir.path())),
            "the login stack ignores GEMINI_DIR: {locations:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agy_auth_report_names_the_location() {
        let found = Ok(AgyCredentialLocation::Keyring);
        let (authenticated, method, source) = agy_auth_report(&found);
        assert!(authenticated);
        assert_eq!(method.as_deref(), Some("AntiGravity OAuth login"));
        assert_eq!(
            source.as_deref(),
            Some("OS keyring (service \"gemini\", account \"antigravity\")")
        );

        let missing = Err(AgyCredentialsNotFound { checked: vec![] });
        assert_eq!(agy_auth_report(&missing), (false, None, None));
    }
}
