// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code (`mcode`) health check (MiniMax Code campaign M15).
//!
//! Availability is `mcode --version` read through the adapter's strict
//! parser, so another program installed as `mcode`, or MiniMax's unrelated
//! `mmx` CLI mistaken for it, is reported as not being MiniMax Code rather than
//! mined for a version. Authentication is the Token Plan key MiniMax Code's
//! built-in provider reads (`MCODE_PROVIDER_API_KEY`), else a MiniMax account
//! login under the data directory
//! (`<data-dir>/auth/<env>/<region>/<client-id>/auth.json`,
//! specs/3rd-Party-Agents/MiniMax-Code.md § Credentials).

use crate::health::types::AgentHealthStatus;
use ah_agents::AgentExecutor;
use std::path::{Path, PathBuf};
use tracing::debug;

/// The display name the health report uses.
const NAME: &str = "MiniMax Code";

/// Get MiniMax Code health status.
pub async fn check_minimax_code_health() -> Option<AgentHealthStatus> {
    debug!("Starting MiniMax Code health check");
    let agent = ah_agents::minimax_code();
    let (available, version, error) = match agent.detect_version().await {
        Ok(version) => (true, Some(version.version), None),
        Err(err) => {
            debug!(error = %err, "MiniMax Code version detection failed");
            (false, None, Some(err.to_string()))
        }
    };

    let (authenticated, auth_method, auth_source) = detect_auth(data_dir().as_deref());
    let mut status = AgentHealthStatus::new(NAME)
        .with_availability(available, version)
        .with_auth(authenticated, auth_method, auth_source);
    if let Some(error) = error {
        status = status.with_error(error);
    }
    if !authenticated && available {
        status = status.with_note(
            "Set MCODE_PROVIDER_API_KEY (a MiniMax Token Plan key), or sign in with \
             `mcode login --region global` (or `--region cn`)",
        );
    }
    Some(status)
}

/// MiniMax Code's data directory: `MINIMAX_DATA_DIR`, else `~/.minimax`.
fn data_dir() -> Option<PathBuf> {
    non_empty_env("MINIMAX_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| ah_core::resolve_real_user_home().map(|home| home.join(".minimax")))
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.trim().is_empty())
}

/// The authentication MiniMax Code would find: the Token Plan key variable,
/// else the first account login in `data_dir`'s OAuth store.
fn detect_auth(data_dir: Option<&Path>) -> (bool, Option<String>, Option<String>) {
    if non_empty_env("MCODE_PROVIDER_API_KEY").is_some() {
        return (
            true,
            Some("MiniMax API key".to_string()),
            Some("MCODE_PROVIDER_API_KEY".to_string()),
        );
    }
    let Some(data_dir) = data_dir else {
        return (false, None, None);
    };
    let auth_root = data_dir.join("auth");
    match find_oauth_login(&auth_root) {
        Some(login) => (
            true,
            Some("MiniMax account login".to_string()),
            Some(login.display().to_string()),
        ),
        None => (false, None, Some(auth_root.display().to_string())),
    }
}

/// The first `auth.json` three directory levels below `auth_root`
/// (`<env>/<region>/<client-id>/auth.json`), in name order.
fn find_oauth_login(auth_root: &Path) -> Option<PathBuf> {
    let sorted_dirs = |dir: &Path| -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();
        dirs
    };
    for env in sorted_dirs(auth_root) {
        for region in sorted_dirs(&env) {
            for client in sorted_dirs(&region) {
                let login = client.join("auth.json");
                if login.is_file() {
                    return Some(login);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::serial(env)]
    fn minimax_code_health_reads_key_then_oauth_store() {
        let _env = crate::test_env::EnvSnapshot::take();
        #[allow(unused_unsafe)]
        unsafe {
            std::env::remove_var("MCODE_PROVIDER_API_KEY");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let (authenticated, _, source) = detect_auth(Some(dir.path()));
        assert!(!authenticated, "no key and no login");
        assert_eq!(
            source,
            Some(dir.path().join("auth").display().to_string())
        );

        let login = dir.path().join("auth/prod/global/client-1/auth.json");
        std::fs::create_dir_all(login.parent().unwrap()).unwrap();
        std::fs::write(&login, "{}").unwrap();
        let (authenticated, method, source) = detect_auth(Some(dir.path()));
        assert!(authenticated);
        assert_eq!(method.as_deref(), Some("MiniMax account login"));
        assert_eq!(source, Some(login.display().to_string()));

        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("MCODE_PROVIDER_API_KEY", "invented-key");
        }
        let (authenticated, method, source) = detect_auth(Some(dir.path()));
        assert!(authenticated);
        assert_eq!(method.as_deref(), Some("MiniMax API key"));
        assert_eq!(source.as_deref(), Some("MCODE_PROVIDER_API_KEY"));
    }
}
