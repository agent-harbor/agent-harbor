// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic credential fixtures shared by real-agent test harnesses.

use std::fs;
use std::path::{Path, PathBuf};

/// Seed the structured OAuth credential written by the real AntiGravity CLI.
///
/// The fixture is deliberately synthetic and may only be used with hermetic
/// proxy routes that redirect every AntiGravity inference and Google auth host
/// to a local scenario server.
pub(crate) fn write_antigravity_oauth_fixture(home_dir: &Path) -> std::io::Result<PathBuf> {
    let credential_path =
        home_dir.join(".gemini").join("antigravity-cli").join("antigravity-oauth-token");
    fs::create_dir_all(
        credential_path.parent().expect("AntiGravity credential path has a parent"),
    )?;
    let credential = serde_json::json!({
        "auth_method": "consumer",
        "token": {
            "access_token": "agent-harbor-test-access-token",
            "token_type": "Bearer",
            "refresh_token": "agent-harbor-test-refresh-token",
            "expiry": "2099-01-01T00:00:00Z"
        }
    });
    fs::write(&credential_path, serde_json::to_vec_pretty(&credential)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(credential_path)
}
