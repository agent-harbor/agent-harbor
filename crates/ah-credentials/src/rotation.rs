// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rotation state management for credential selection.
//!
//! This module implements persistent state tracking for the round-robin credential
//! selection strategy (M9, Strategy 1). It maintains per-agent rotation indices
//! that survive process restarts, allowing the system to continue cycling through
//! accounts from where it left off.
//!
//! The rotation state is stored in `{credentials-dir}/rotation-state.toml` and
//! contains a simple map from agent type to the last-used index.

use crate::{
    config::CredentialsConfig,
    error::{Error, Result},
    types::AgentSoftware,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::fs as async_fs;
use tracing::{debug, warn};

/// Persistent rotation state for round-robin credential selection.
///
/// Tracks the current rotation index per agent type, enabling the system to
/// cycle through active accounts evenly across sessions.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RotationState {
    /// Map from agent CLI name (e.g., "codex", "claude") to the last-used index.
    /// The index refers to the position in the sorted list of active accounts.
    #[serde(default)]
    pub indices: HashMap<String, usize>,
}

impl RotationState {
    /// Create a new empty rotation state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get the current rotation index for an agent type.
    ///
    /// Returns 0 if no index has been recorded for this agent.
    pub fn get_index(&self, agent: &AgentSoftware) -> usize {
        self.indices.get(agent.cli_arg()).copied().unwrap_or(0)
    }

    /// Set the rotation index for an agent type.
    pub fn set_index(&mut self, agent: &AgentSoftware, index: usize) {
        self.indices.insert(agent.cli_arg().to_string(), index);
    }

    /// Advance the rotation index for an agent type, wrapping at the given count.
    ///
    /// Returns the new index after advancing. If count is 0, returns 0.
    pub fn advance_index(&mut self, agent: &AgentSoftware, count: usize) -> usize {
        if count == 0 {
            return 0;
        }
        let current = self.get_index(agent);
        let next = (current + 1) % count;
        self.set_index(agent, next);
        next
    }

    /// Get the next index without advancing (peek at what would be selected).
    ///
    /// Returns the current index, wrapped to be valid for the given count.
    pub fn peek_next_index(&self, agent: &AgentSoftware, count: usize) -> usize {
        if count == 0 {
            return 0;
        }
        self.get_index(agent) % count
    }
}

/// Load rotation state from disk.
///
/// Returns an empty RotationState if the file doesn't exist or can't be parsed.
/// Errors during parsing are logged but don't cause failures - we start fresh.
pub async fn load_rotation_state(config: &CredentialsConfig) -> Result<RotationState> {
    let state_file = config.rotation_state_file()?;

    if !state_file.exists() {
        debug!("No rotation state file found, starting fresh");
        return Ok(RotationState::new());
    }

    match async_fs::read_to_string(&state_file).await {
        Ok(content) => match toml::from_str(&content) {
            Ok(state) => {
                debug!("Loaded rotation state from {}", state_file.display());
                Ok(state)
            }
            Err(e) => {
                warn!(
                    "Failed to parse rotation state from {}: {}. Starting fresh.",
                    state_file.display(),
                    e
                );
                Ok(RotationState::new())
            }
        },
        Err(e) => {
            warn!(
                "Failed to read rotation state from {}: {}. Starting fresh.",
                state_file.display(),
                e
            );
            Ok(RotationState::new())
        }
    }
}

/// Save rotation state to disk.
///
/// Creates the parent directories if they don't exist.
pub async fn save_rotation_state(config: &CredentialsConfig, state: &RotationState) -> Result<()> {
    let state_file = config.rotation_state_file()?;

    // Ensure parent directory exists
    if let Some(parent) = state_file.parent() {
        if !parent.exists() {
            async_fs::create_dir_all(parent).await?;
        }
    }

    let content = toml::to_string_pretty(state)
        .map_err(|e| Error::Config(format!("Failed to serialize rotation state: {}", e)))?;

    // Write to temp file first, then rename for atomicity
    let temp_file = state_file.with_extension("tmp");
    async_fs::write(&temp_file, &content).await?;

    // Set permissions on Unix (0600)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = async_fs::metadata(&temp_file).await?;
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        async_fs::set_permissions(&temp_file, permissions).await?;
    }

    // Atomic rename
    async_fs::rename(&temp_file, &state_file).await?;

    debug!("Saved rotation state to {}", state_file.display());
    Ok(())
}

/// Load rotation state, advance the index for an agent, and save.
///
/// This is a convenience function for the common pattern of:
/// 1. Load state
/// 2. Get and advance index
/// 3. Save state
///
/// Returns the index that should be used (before advancing).
pub async fn advance_and_save(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    account_count: usize,
) -> Result<usize> {
    let mut state = load_rotation_state(config).await?;
    let index = state.peek_next_index(agent, account_count);
    state.advance_index(agent, account_count);
    save_rotation_state(config, &state).await?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_test_config(temp_dir: &TempDir) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(temp_dir.path().to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    // =========================================================================
    // M9 Verification: Round-Robin Persistence Tests
    // =========================================================================

    /// Test: Rotation index survives process restart.
    ///
    /// This verifies M9 Verification Requirement 2:
    /// "Unit tests for round-robin persistence: rotation index survives process restart."
    #[tokio::test]
    async fn test_rotation_state_persistence() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        // Create storage directory
        let storage_dir = config.storage_dir().unwrap();
        tokio::fs::create_dir_all(&storage_dir).await.unwrap();

        // Set up initial state
        let mut state = RotationState::new();
        state.set_index(&AgentSoftware::Claude, 2);
        state.set_index(&AgentSoftware::Codex, 5);

        // Save state (simulating process ending)
        save_rotation_state(&config, &state).await.unwrap();

        // Load state (simulating new process starting)
        let loaded_state = load_rotation_state(&config).await.unwrap();

        // Verify indices survived
        assert_eq!(
            loaded_state.get_index(&AgentSoftware::Claude),
            2,
            "Claude index should survive restart"
        );
        assert_eq!(
            loaded_state.get_index(&AgentSoftware::Codex),
            5,
            "Codex index should survive restart"
        );
    }

    /// Test: Index wraps around correctly.
    #[test]
    fn test_rotation_index_wraps_around() {
        let mut state = RotationState::new();

        // Set index to last position
        state.set_index(&AgentSoftware::Claude, 2);

        // Advance with 3 accounts (0, 1, 2)
        let next = state.advance_index(&AgentSoftware::Claude, 3);
        assert_eq!(next, 0, "Should wrap to 0 after reaching end");

        // Continue advancing
        let next = state.advance_index(&AgentSoftware::Claude, 3);
        assert_eq!(next, 1, "Should continue from 0 to 1");
    }

    /// Test: Empty rotation state returns index 0.
    #[test]
    fn test_rotation_empty_state_returns_zero() {
        let state = RotationState::new();
        assert_eq!(
            state.get_index(&AgentSoftware::Claude),
            0,
            "Empty state should return 0"
        );
    }

    /// Test: peek_next_index doesn't modify state.
    #[test]
    fn test_peek_does_not_modify_state() {
        let mut state = RotationState::new();
        state.set_index(&AgentSoftware::Codex, 1);

        // Peek multiple times
        let peek1 = state.peek_next_index(&AgentSoftware::Codex, 5);
        let peek2 = state.peek_next_index(&AgentSoftware::Codex, 5);

        assert_eq!(peek1, 1, "First peek should return current index");
        assert_eq!(peek2, 1, "Second peek should return same index");
        assert_eq!(
            state.get_index(&AgentSoftware::Codex),
            1,
            "State should be unchanged"
        );
    }

    /// Test: advance_and_save atomic operation.
    #[tokio::test]
    async fn test_advance_and_save_atomic() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        // Create storage directory
        let storage_dir = config.storage_dir().unwrap();
        tokio::fs::create_dir_all(&storage_dir).await.unwrap();

        // First call should return 0 and advance to 1
        let idx1 = advance_and_save(&config, &AgentSoftware::Claude, 3).await.unwrap();
        assert_eq!(idx1, 0, "First call should return index 0");

        // Second call should return 1 and advance to 2
        let idx2 = advance_and_save(&config, &AgentSoftware::Claude, 3).await.unwrap();
        assert_eq!(idx2, 1, "Second call should return index 1");

        // Third call should return 2 and wrap to 0
        let idx3 = advance_and_save(&config, &AgentSoftware::Claude, 3).await.unwrap();
        assert_eq!(idx3, 2, "Third call should return index 2");

        // Fourth call should return 0 (wrapped)
        let idx4 = advance_and_save(&config, &AgentSoftware::Claude, 3).await.unwrap();
        assert_eq!(idx4, 0, "Fourth call should wrap to index 0");
    }

    /// Test: Load gracefully handles missing file.
    #[tokio::test]
    async fn test_load_missing_file_returns_empty() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        // Don't create any file
        let state = load_rotation_state(&config).await.unwrap();
        assert!(
            state.indices.is_empty(),
            "Missing file should result in empty state"
        );
    }

    /// Test: Load gracefully handles corrupted file.
    #[tokio::test]
    async fn test_load_corrupted_file_returns_empty() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        // Create corrupted state file
        let storage_dir = config.storage_dir().unwrap();
        tokio::fs::create_dir_all(&storage_dir).await.unwrap();
        let state_file = config.rotation_state_file().unwrap();
        tokio::fs::write(&state_file, "this is not valid TOML [[[").await.unwrap();

        // Should return empty state, not error
        let state = load_rotation_state(&config).await.unwrap();
        assert!(
            state.indices.is_empty(),
            "Corrupted file should result in empty state"
        );
    }

    /// Test: TOML round-trip preserves all data.
    #[test]
    fn test_rotation_state_toml_round_trip() {
        let mut state = RotationState::new();
        state.set_index(&AgentSoftware::Claude, 3);
        state.set_index(&AgentSoftware::Codex, 7);
        state.set_index(&AgentSoftware::CursorCli, 1);

        // Serialize to TOML
        let toml_str = toml::to_string_pretty(&state).unwrap();

        // Deserialize back
        let loaded: RotationState = toml::from_str(&toml_str).unwrap();

        assert_eq!(loaded.get_index(&AgentSoftware::Claude), 3);
        assert_eq!(loaded.get_index(&AgentSoftware::Codex), 7);
        assert_eq!(loaded.get_index(&AgentSoftware::CursorCli), 1);
    }

    /// Test: Independent agent indices don't interfere.
    #[test]
    fn test_independent_agent_indices() {
        let mut state = RotationState::new();

        // Advance Claude 5 times
        for _ in 0..5 {
            state.advance_index(&AgentSoftware::Claude, 10);
        }

        // Advance Codex 2 times
        for _ in 0..2 {
            state.advance_index(&AgentSoftware::Codex, 10);
        }

        // Indices should be independent
        assert_eq!(
            state.get_index(&AgentSoftware::Claude),
            5,
            "Claude should be at 5"
        );
        assert_eq!(
            state.get_index(&AgentSoftware::Codex),
            2,
            "Codex should be at 2"
        );
        assert_eq!(
            state.get_index(&AgentSoftware::CursorCli),
            0,
            "Untouched agent should be at 0"
        );
    }
}
