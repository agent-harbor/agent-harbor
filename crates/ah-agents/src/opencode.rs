// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode agent credential and configuration management.
//!
//! OpenCode stores credentials in `~/.local/share/opencode/auth.json` following the XDG
//! Base Directory Specification. When `$HOME` is overridden (as Agent Harbor does for
//! session isolation), OpenCode will use `$HOME/.local/share/opencode/` automatically.
//!
//! This module provides helpers for preparing the OpenCode data directory in session
//! home directories, enabling credential reuse from the user's system home.
//!
//! References:
//! - OpenCode documentation: <https://opencode.ai/docs/config/>
//! - XDG Base Directory Spec: <https://specifications.freedesktop.org/basedir-spec/latest/>

use crate::traits::{AgentError, AgentResult};
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::debug;

/// Credential paths for OpenCode.
/// These paths are relative to the HOME directory.
///
/// OpenCode follows XDG Base Directory Specification:
/// - Data: `$XDG_DATA_HOME/opencode/` (defaults to `~/.local/share/opencode/`)
/// - Config: `$XDG_CONFIG_HOME/opencode/` (defaults to `~/.config/opencode/`)
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        // Authentication file containing API keys and OAuth tokens
        PathBuf::from(".local/share/opencode/auth.json"),
    ]
}

/// Config paths for OpenCode.
/// These paths are relative to the HOME directory.
pub fn config_paths() -> Vec<PathBuf> {
    vec![
        // Global configuration file
        PathBuf::from(".config/opencode/.opencode.json"),
        PathBuf::from(".config/opencode/opencode.json"),
    ]
}

/// Prepare the session's OpenCode data directory.
///
/// This function:
/// 1. Creates the `.local/share/opencode` directory inside `session_home` if it doesn't exist
/// 2. Copies OpenCode credentials from the user's system home directory if `copy_credentials` is true
///    and the credentials haven't already been populated (e.g., by a credential manager)
///
/// OpenCode uses XDG directories, so when `$HOME` is set to the session home, it will
/// automatically look for config in `$HOME/.local/share/opencode/`.
///
/// This is used by `AcpAgent` when launching `opencode-local acp`.
///
/// # Arguments
/// * `session_home` - The session's HOME directory (e.g., `~/.agent-harbor/agents/opencode/`)
/// * `copy_credentials` - Whether to copy credentials from the user's system home
///
/// # Returns
/// Ok(()) on success
pub async fn prepare_session_opencode_home(
    session_home: &Path,
    copy_credentials: bool,
) -> AgentResult<()> {
    let opencode_data_dir = session_home.join(".local/share/opencode");

    // Create the data directory if it doesn't exist
    if !opencode_data_dir.exists() {
        fs::create_dir_all(&opencode_data_dir).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to create OpenCode data directory {:?}: {}",
                opencode_data_dir, e
            ))
        })?;
    }

    // Copy credentials from system home if requested.
    // Always copy fresh credentials to ensure we have the latest tokens (they may have been
    // refreshed in the user's home). This is safe because we're copying FROM the user's
    // credentials TO the session directory, not the other way around.
    if copy_credentials {
        if let Some(system_home) = ah_core::resolve_real_user_home() {
            if system_home != session_home {
                // Copy credentials
                let paths = credential_paths();
                if let Err(e) =
                    crate::credentials::copy_files(&paths, &system_home, session_home).await
                {
                    debug!(
                        "Failed to copy OpenCode credentials (may not exist in system home): {}",
                        e
                    );
                }

                // Also copy config files for consistent behavior
                let config_paths = config_paths();
                if let Err(e) =
                    crate::credentials::copy_files(&config_paths, &system_home, session_home).await
                {
                    debug!(
                        "Failed to copy OpenCode config (may not exist in system home): {}",
                        e
                    );
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies credential_paths includes opencode auth.json.
    #[test]
    fn test_credential_paths() {
        let paths = credential_paths();
        assert!(paths.contains(&PathBuf::from(".local/share/opencode/auth.json")));
    }

    /// Verifies config_paths includes both opencode config file variants.
    #[test]
    fn test_config_paths() {
        let paths = config_paths();
        assert!(paths.contains(&PathBuf::from(".config/opencode/.opencode.json")));
        assert!(paths.contains(&PathBuf::from(".config/opencode/opencode.json")));
    }

    /// Verifies opencode data directory created in session home.
    #[tokio::test]
    async fn test_prepare_session_opencode_home_creates_directory() {
        let temp = TempDir::new().unwrap();
        let session_home = temp.path();

        // Run without copying credentials (no system home match)
        let result = prepare_session_opencode_home(session_home, false).await;
        assert!(result.is_ok());

        // Verify directory was created
        let opencode_dir = session_home.join(".local/share/opencode");
        assert!(opencode_dir.exists());
    }
}
