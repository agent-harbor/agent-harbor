// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI health check implementation.

use crate::health::types::AgentHealthStatus;
use ah_agents::AgentExecutor;
use std::path::PathBuf;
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

    let (authenticated, auth_method, auth_source) = detect_agy_auth(&agy_agent).await;

    let mut status = AgentHealthStatus::new("AntiGravity CLI")
        .with_availability(available, version)
        .with_auth(authenticated, auth_method, auth_source);

    if let Some(error) = error {
        status = status.with_error(error);
    }

    if !authenticated && available {
        status = status.with_note(
            "Run `agy` once and sign in to populate ~/.gemini/antigravity-cli/antigravity-oauth-token",
        );
    }

    if !agy_package_available_in_devshell() {
        status = status.with_note(
            "`agy` is not available from this nixpkgs pin; use the devshell `agy-install-note` hook or a nixpkgs with pkgs.antigravity",
        );
    }

    Some(status)
}

async fn detect_agy_auth(
    agy_agent: &ah_agents::antigravity::AntiGravityAgent,
) -> (bool, Option<String>, Option<String>) {
    // agy authenticates via a stored OAuth token only; it has no API-key env
    // surface (the binary contains no AGY_API_KEY).
    match agy_agent.get_user_api_key().await {
        Ok(Some(_)) => (
            true,
            Some("AntiGravity OAuth token".to_string()),
            agy_auth_path().map(|path| path.display().to_string()),
        ),
        Ok(None) => (
            false,
            None,
            agy_auth_path().map(|path| path.display().to_string()),
        ),
        Err(err) => {
            debug!(error = %err, "AntiGravity CLI auth probe failed");
            (
                false,
                None,
                agy_auth_path().map(|path| path.display().to_string()),
            )
        }
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.trim().is_empty())
}

/// Resolve agy's OAuth token, honouring the `GEMINI_DIR` relocation knob.
///
/// agy stores nothing under `~/.antigravity`; see
/// `specs/Research/AntiGravity-Session-File-Format.md`.
fn agy_auth_path() -> Option<PathBuf> {
    non_empty_env("GEMINI_DIR")
        .map(PathBuf::from)
        .or_else(|| ah_core::resolve_real_user_home().map(|home| home.join(".gemini")))
        .map(|gemini_dir| gemini_dir.join("antigravity-cli").join("antigravity-oauth-token"))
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

    #[test]
    fn agy_auth_path_prefers_gemini_dir() {
        let home = tempfile::tempdir().expect("tempdir");
        let _guard = EnvGuard::set("GEMINI_DIR", home.path());

        assert_eq!(
            agy_auth_path(),
            Some(home.path().join("antigravity-cli").join("antigravity-oauth-token"))
        );
    }
}
