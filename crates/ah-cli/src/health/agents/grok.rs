// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI health check implementation.

use crate::health::types::AgentHealthStatus;
use ah_agents::AgentExecutor;
use std::path::PathBuf;
use tracing::debug;

/// Get Grok Build CLI health status.
pub async fn check_grok_health() -> Option<AgentHealthStatus> {
    debug!("Starting Grok Build CLI health check");
    let grok_agent = ah_agents::grok();

    let (available, version, error) = match grok_agent.detect_version().await {
        Ok(version) => (true, Some(version.version), None),
        Err(err) => {
            debug!(error = %err, "Grok Build CLI version detection failed");
            (false, None, Some(err.to_string()))
        }
    };

    let (authenticated, auth_method, auth_source) = detect_grok_auth(&grok_agent).await;

    let mut status = AgentHealthStatus::new("Grok Build CLI")
        .with_availability(available, version)
        .with_auth(authenticated, auth_method, auth_source);

    if let Some(error) = error {
        status = status.with_error(error);
    }

    if !authenticated && available {
        status = status.with_note(
            "Try setting XAI_API_KEY, running `grok login`, or seeding GROK_HOME/auth.json",
        );
    }

    if !grok_package_available_in_devshell() {
        status = status.with_note(
            "`grok` is not available from this nixpkgs pin; use the devshell `grok-install-note` hook or a newer nixpkgs with pkgs.grok",
        );
    }

    Some(status)
}

async fn detect_grok_auth(
    grok_agent: &ah_agents::grok::GrokAgent,
) -> (bool, Option<String>, Option<String>) {
    if non_empty_env("XAI_API_KEY").is_some() {
        return (
            true,
            Some("API Key".to_string()),
            Some("XAI_API_KEY".to_string()),
        );
    }

    match grok_agent.get_user_api_key().await {
        Ok(Some(_)) => (
            true,
            Some("Grok auth.json".to_string()),
            grok_auth_path().map(|path| path.display().to_string()),
        ),
        Ok(None) => (
            false,
            None,
            grok_auth_path().map(|path| path.display().to_string()),
        ),
        Err(err) => {
            debug!(error = %err, "Grok Build CLI auth probe failed");
            (
                false,
                None,
                grok_auth_path().map(|path| path.display().to_string()),
            )
        }
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.trim().is_empty())
}

fn grok_auth_path() -> Option<PathBuf> {
    non_empty_env("GROK_HOME")
        .map(PathBuf::from)
        .or_else(|| ah_core::resolve_real_user_home().map(|home| home.join(".grok")))
        .map(|home| home.join("auth.json"))
}

fn grok_package_available_in_devshell() -> bool {
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path).find(|dir| {
                let candidate = dir.join(if cfg!(windows) { "grok.exe" } else { "grok" });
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

    #[test]
    #[serial_test::serial(env)]
    fn grok_auth_path_prefers_grok_home() {
        let _env = crate::test_env::EnvSnapshot::take();
        let home = tempfile::tempdir().expect("tempdir");
        let _guard = EnvGuard::set("GROK_HOME", home.path());

        assert_eq!(grok_auth_path(), Some(home.path().join("auth.json")));
    }
}
