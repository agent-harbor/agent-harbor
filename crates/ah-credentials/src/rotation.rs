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
    storage::{
        create_dir_with_permissions, credential_temp_file_path, lock_credential_file,
        write_private_temp_file,
    },
    types::AgentSoftware,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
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
///
/// `rotation-state.toml` is a single file shared by every credential writer in
/// every process — round-robin selection advances and saves it on each
/// `ah agent start`, and two parallel launches are a supported workflow. The
/// rename below is atomic, but staging is not: without serialization two
/// writers interleave their writes into the staging file and then both publish,
/// so the file that lands on disk can be a mixture of both (or truncated).
///
/// That failure is quieter here than it is for the account registry:
/// [`load_rotation_state`] deliberately swallows parse errors and starts fresh,
/// so a torn publication does not surface as an error at all — it silently
/// resets every agent's rotation index to zero and re-pins selection to the
/// first account. Two defences, because either alone is incomplete:
///
/// * The whole stage-and-publish window is held under the crate's advisory
///   credential-file lock ([`lock_credential_file`]), which already carries the
///   correct cross-platform contention classification and retry deadline.
/// * The staging path is unique per writer ([`credential_temp_file_path`]), so
///   a crashed writer cannot leave debris that a later writer adopts or is
///   blocked by, and a hypothetical writer that bypasses the lock still cannot
///   corrupt ours.
pub async fn save_rotation_state(config: &CredentialsConfig, state: &RotationState) -> Result<()> {
    let state_file = config.rotation_state_file()?;
    ensure_rotation_state_dir(&state_file).await?;

    // Serialize the entire stage-and-publish window against other writers.
    // Held until this function returns, i.e. past the rename.
    let _lock = lock_credential_file(&state_file).await?;

    publish_rotation_state_while_locked(&state_file, state).await
}

/// Make sure the directory that holds `rotation-state.toml` exists and is
/// owner-only, so that both the advisory lock file and the staging file can be
/// created beside it.
///
/// That directory is the credentials directory itself, and a round-robin
/// launch can be the first thing to create it. It is created `0700` by
/// `mkdir(2)` itself, an existing one of this user's is tightened to `0700`,
/// and one that belongs to another user is refused
/// ([`create_dir_with_permissions`]); a default-mode `create_dir_all` here
/// left the directory, and with it the names of every account and agent
/// under `keys/`, readable by every local user (audit-mgr #638).
///
/// This must run *before* [`lock_credential_file`], which opens
/// `.rotation-state.toml.lock` in that same directory.
async fn ensure_rotation_state_dir(state_file: &Path) -> Result<()> {
    let parent = state_file
        .parent()
        .ok_or_else(|| Error::PermissionDenied(state_file.to_path_buf()))?;
    create_dir_with_permissions(parent, 0o700).await
}

/// Serialize `state` and publish it at `state_file`.
///
/// Callers must already hold the rotation-state lock for `state_file` and must
/// not acquire it again: [`lock_credential_file`] is *not* reentrant on either
/// platform. It opens a fresh handle to `.rotation-state.toml.lock` on every
/// call, and both backends key their lock on that handle rather than on the
/// process — `flock(2)` on the open file description, `LockFileEx` on the file
/// object — so a second acquisition from the same process, even the same
/// thread, contends with the first and can only end in the crate's 10s
/// `TimedOut`. Hence this helper exists and both public entry points route
/// through it while holding the lock exactly once.
async fn publish_rotation_state_while_locked(
    state_file: &Path,
    state: &RotationState,
) -> Result<()> {
    let content = toml::to_string_pretty(state)
        .map_err(|e| Error::Config(format!("Failed to serialize rotation state: {}", e)))?;

    // Stage into a writer-unique temporary file, then rename for atomicity.
    let temp_file = credential_temp_file_path(state_file)?;
    match stage_and_publish_state(&temp_file, state_file, content.as_bytes()).await {
        Ok(()) => {
            debug!("Saved rotation state to {}", state_file.display());
            Ok(())
        }
        Err(error) => {
            // Best-effort cleanup so a failed save leaves no debris behind; the
            // cleanup result is deliberately discarded so it cannot mask `error`.
            let _ = async_fs::remove_file(&temp_file).await;
            Err(error)
        }
    }
}

/// Write `content` to `temp_file` with private permissions and publish it at
/// `state_file` with an atomic rename. Callers must hold the rotation-state
/// lock and are responsible for removing `temp_file` when this returns an
/// error.
///
/// The staging file is created `0600` and its mode set to exactly `0600` on
/// its own handle before any content is written
/// ([`write_private_temp_file`]), so `rotation-state.toml` is never
/// reachable with any other mode: the rename publishes that inode as it is.
async fn stage_and_publish_state(
    temp_file: &Path,
    state_file: &Path,
    content: &[u8],
) -> Result<()> {
    write_private_temp_file(temp_file, content).await?;

    // Atomic rename
    async_fs::rename(temp_file, state_file).await?;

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
///
/// The whole read-modify-write window runs under a single hold of the
/// rotation-state lock. Serializing only the publication is not enough here:
/// the index this function *returns* is the value each caller uses to pick an
/// account out of the same sorted list
/// (`ah-cli/src/agent/credential_selection.rs`), so two parallel launches that
/// read the same index are both handed it and both run against the same
/// account — round-robin silently stops rotating. That collision is invisible
/// downstream because the state file both writers publish is perfectly
/// well-formed; only the returned values differ from what round-robin promises.
///
/// [`save_rotation_state`] is deliberately *not* called from here:
/// [`lock_credential_file`] is not reentrant (see
/// [`publish_rotation_state_while_locked`]), so calling it while holding the
/// lock would self-block for the full 10s deadline and then fail. Publication
/// therefore goes through the shared while-locked helper instead.
///
/// Like [`save_rotation_state`], this inherits the credential lock's bounded
/// wait: under contention it retries up to the crate's 10s deadline and then
/// reports `Io`/`TimedOut` rather than hanging.
pub async fn advance_and_save(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    account_count: usize,
) -> Result<usize> {
    let state_file = config.rotation_state_file()?;
    ensure_rotation_state_dir(&state_file).await?;

    // One hold, covering the load, the peek, the advance and the publish.
    let _lock = lock_credential_file(&state_file).await?;

    let mut state = load_rotation_state(config).await?;
    let index = state.peek_next_index(agent, account_count);
    state.advance_index(agent, account_count);
    publish_rotation_state_while_locked(&state_file, &state).await?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestLog;
    use std::fs;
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

    // =========================================================================
    // The modes of what a rotation writes (audit-mgr #638)
    //
    // The credentials directory is owner-only (0700): its listing names every
    // account and agent. `rotation-state.toml`, its lock file and its staging
    // file are 0600. Each mode must be set by the code, not left to the umask,
    // so the fresh-store checks run under a umask that would expose a mode left
    // to it ([`crate::umask_test`]).
    // =========================================================================

    /// Two rotations, the first into a store that does not exist yet, each
    /// followed by a check of every mode: the credentials directory 0700;
    /// `rotation-state.toml` and its lock file 0600; and no staging file left
    /// behind (the staging file is the inode the rename publishes as
    /// `rotation-state.toml`, so its mode is the one checked there).
    #[cfg(unix)]
    fn rotate_into_a_fresh_store_and_check_every_mode(log: &TestLog) {
        use crate::umask_test::mode_of;
        use std::os::unix::fs::PermissionsExt as _;

        let home = TempDir::new().unwrap();
        // The test's own scratch directory is owner-only whatever the umask,
        // so every mode checked below is the code's doing.
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = make_test_config(&home);
        let storage_dir = config.storage_dir().unwrap();
        let state_file = config.rotation_state_file().unwrap();
        let lock_file = storage_dir.join(".rotation-state.toml.lock");
        assert!(
            !storage_dir.exists(),
            "the store must not exist before the first rotation"
        );

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for (round, expected_index) in [(1, 0), (2, 1)] {
            let index = runtime
                .block_on(advance_and_save(&config, &AgentSoftware::Claude, 3))
                .unwrap_or_else(|error| panic!("rotation {round} failed: {error}"));
            assert_eq!(index, expected_index, "rotation {round}");
            for (what, path, expected) in [
                ("credentials directory", &storage_dir, 0o700),
                ("rotation-state.toml", &state_file, 0o600),
                ("rotation-state lock file", &lock_file, 0o600),
            ] {
                let actual = mode_of(path);
                log.append(format!("rotation {round}: {what} {actual:o}"));
                assert_eq!(
                    actual, expected,
                    "rotation {round}: the {what} has mode {actual:o}, not {expected:o}"
                );
            }
            let mut entries: Vec<String> = fs::read_dir(&storage_dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            entries.sort();
            assert_eq!(
                entries,
                [".rotation-state.toml.lock", "rotation-state.toml"],
                "rotation {round}: the store holds something besides the state and its lock"
            );
        }
    }

    /// Under the most permissive umask (0o000), the store a rotation creates
    /// is still owner-only. A default-mode `create_dir_all` left the
    /// credentials directory 0777 here (0755 under the usual umask).
    #[cfg(unix)]
    #[test]
    fn a_rotation_creates_an_owner_only_store_under_a_permissive_umask() {
        let log = TestLog::new("rotation_modes_under_permissive_umask");
        crate::umask_test::run_under_umask(
            &log,
            "rotation::tests::a_rotation_creates_an_owner_only_store_under_a_permissive_umask",
            crate::umask_test::PERMISSIVE,
            || rotate_into_a_fresh_store_and_check_every_mode(&log),
        );
    }

    /// Under a umask that takes the owner's own write and search bits away
    /// (0o377), a rotation's directory and files still come out exactly 0700
    /// and 0600: the modes are set, not left to the umask.
    #[cfg(unix)]
    #[test]
    fn a_rotation_sets_exact_modes_under_an_owner_narrowing_umask() {
        let log = TestLog::new("rotation_modes_under_owner_narrowing_umask");
        crate::umask_test::run_under_umask(
            &log,
            "rotation::tests::a_rotation_sets_exact_modes_under_an_owner_narrowing_umask",
            crate::umask_test::OWNER_NARROWING,
            || rotate_into_a_fresh_store_and_check_every_mode(&log),
        );
    }

    /// An existing credentials directory of this user's that everyone may list
    /// (0755, as a default-mode `create_dir_all` left it) is tightened to 0700
    /// by the next rotation, the round-robin selection's save.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_rotation_tightens_an_existing_listable_credentials_dir_of_this_users() {
        use crate::umask_test::mode_of;
        use std::os::unix::fs::PermissionsExt as _;

        let log = TestLog::new("rotation_tightens_existing_credentials_dir");
        let home = TempDir::new().unwrap();
        let config = make_test_config(&home);
        let storage_dir = config.storage_dir().unwrap();
        fs::create_dir(&storage_dir).unwrap();
        fs::set_permissions(&storage_dir, fs::Permissions::from_mode(0o755)).unwrap();

        save_rotation_state(&config, &RotationState::new()).await.unwrap();

        let mode = mode_of(&storage_dir);
        log.append(format!("credentials directory after the save: {mode:o}"));
        assert_eq!(mode, 0o700, "the credentials directory was left {mode:o}");
    }

    // =========================================================================
    // Concurrent publication of rotation-state.toml
    //
    // `save_rotation_state` defends the shared `rotation-state.toml` with two
    // mechanisms, and the three tests below are written so that each mechanism
    // has at least one test that fails when only that mechanism is removed:
    //
    //   * `concurrent_save_rotation_state_publishes_exactly_one_writers_state`
    //     fails only when neither defence is present.
    //   * `save_rotation_state_blocks_until_the_rotation_state_lock_is_released`
    //     fails when the advisory lock is removed.
    //   * `save_rotation_state_is_not_wedged_by_stale_shared_staging_debris`
    //     fails when the writer-unique staging name is removed.
    // =========================================================================

    /// Build a rotation state with `entries` distinct agent keys, so that
    /// different writers serialize to reliably different byte lengths.
    fn state_with_entries(writer: usize, entries: usize) -> RotationState {
        let mut state = RotationState::new();
        for index in 0..entries {
            state.indices.insert(format!("w{writer}-agent-{index:04}"), index);
        }
        state
    }

    /// Concurrent `save_rotation_state` writers must never publish a mixed
    /// rotation state, and must never fail because another writer moved their
    /// staging file.
    ///
    /// `rotation-state.toml` is written on the ordinary launch path — round-robin
    /// selection calls [`advance_and_save`] on every `ah agent start` — and two
    /// parallel launches are supported, so this is reachable in normal operation
    /// rather than theoretical. The pre-fix implementation staged every writer
    /// through one fixed `rotation-state.tmp` with no lock, which fails in two
    /// observable ways:
    ///
    /// * the first writer's `rename` moves the shared staging file away, so a
    ///   second writer's `rename` reports `NotFound` and `save_rotation_state`
    ///   returns `Err` even though nothing is actually wrong; and
    /// * two writers' bytes interleave in the shared staging file, and the
    ///   atomic rename then publishes the mixture.
    ///
    /// The second symptom is *silent* for this file, which is why the assertion
    /// is on bytes rather than on a later load: [`load_rotation_state`]
    /// deliberately swallows parse errors and returns an empty state, so a torn
    /// publication reports no error at all — it just resets every agent's
    /// rotation index to zero and re-pins selection to the first account.
    ///
    /// Real OS threads with real file I/O are used deliberately: the defect is
    /// in the file operations themselves, so a simulated interleaving would not
    /// reproduce it.
    #[test]
    fn concurrent_save_rotation_state_publishes_exactly_one_writers_state() {
        const WRITERS: usize = 6;
        const ITERATIONS: usize = 40;
        const ENTRIES_PER_WRITER: usize = 40;

        let log = TestLog::new("concurrent_save_rotation_state");
        let storage = TempDir::new().expect("create credentials storage directory");
        let config = CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let state_file = config.rotation_state_file().expect("resolve rotation-state.toml path");

        // Give every writer a differently sized state so that a torn or
        // interleaved publication cannot coincidentally equal a legitimate one.
        let payloads: Vec<(usize, RotationState, String)> = (0..WRITERS)
            .map(|writer| {
                let state = state_with_entries(writer, (writer + 1) * ENTRIES_PER_WRITER);
                let encoded = toml::to_string_pretty(&state).expect("serialize rotation state");
                (writer, state, encoded)
            })
            .collect();
        let expected: Vec<&str> = payloads.iter().map(|(_, _, text)| text.as_str()).collect();

        let start = std::sync::Barrier::new(WRITERS + 1);
        let finished = std::sync::atomic::AtomicBool::new(false);
        let violations: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

        std::thread::scope(|scope| {
            // Watch the published file while the writers run: with a serialized
            // stage-and-publish window it can only ever be readable as exactly
            // one writer's state.
            let observer = scope.spawn(|| {
                start.wait();
                while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                    // A failed read (e.g. a momentary sharing conflict with the
                    // rename on Windows) is not a violation; unexpected *bytes*
                    // are.
                    if let Ok(bytes) = fs::read(&state_file) {
                        let observed = String::from_utf8_lossy(&bytes);
                        if !expected.iter().any(|candidate| *candidate == observed) {
                            violations.lock().expect("record violation").push(format!(
                                "rotation-state.toml was observed holding {} bytes matching no \
                                 writer's state (expected one of {:?} bytes); this is a mixed or \
                                 torn publication",
                                bytes.len(),
                                expected.iter().map(|text| text.len()).collect::<Vec<_>>()
                            ));
                            return;
                        }
                    }
                    std::thread::yield_now();
                }
            });

            let writers: Vec<_> = payloads
                .iter()
                .map(|(writer, state, _)| {
                    let config = &config;
                    let start = &start;
                    let violations = &violations;
                    scope.spawn(move || {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .build()
                            .expect("build writer runtime");
                        start.wait();
                        for iteration in 0..ITERATIONS {
                            if let Err(error) = runtime.block_on(save_rotation_state(config, state))
                            {
                                violations.lock().expect("record violation").push(format!(
                                    "writer {writer} iteration {iteration}: save_rotation_state \
                                     failed under concurrency: {error}"
                                ));
                            }
                        }
                    })
                })
                .collect();

            for writer in writers {
                writer.join().expect("writer thread panicked");
            }
            finished.store(true, std::sync::atomic::Ordering::Relaxed);
            observer.join().expect("observer thread panicked");
        });

        let violations = violations.into_inner().expect("collect violations");
        assert!(
            violations.is_empty(),
            "{} concurrent writers of rotation-state.toml raced: {:#?}",
            WRITERS,
            violations
        );

        let published = fs::read(&state_file).expect("read the published rotation state");
        let published = String::from_utf8(published).expect("published state must be UTF-8");
        assert!(
            expected.iter().any(|candidate| *candidate == published),
            "the published rotation state is not byte-identical to any single writer's state \
             ({} bytes, expected one of {:?})",
            published.len(),
            expected.iter().map(|text| text.len()).collect::<Vec<_>>()
        );
        let parsed: RotationState =
            toml::from_str(&published).expect("published rotation state must parse as TOML");
        assert!(
            payloads.iter().any(|(_, state, _)| state.indices.len() == parsed.indices.len()),
            "published rotation state holds {} indices, which matches no writer",
            parsed.indices.len()
        );

        // A unique staging path plus cleanup on the error paths means no writer
        // may leave staging debris behind.
        let debris: Vec<String> = fs::read_dir(storage.path())
            .expect("list the credentials storage directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            debris.is_empty(),
            "concurrent saves left staging debris behind: {debris:?}"
        );

        log.append(format!(
            "{WRITERS} writers x {ITERATIONS} saves published {} bytes intact",
            published.len()
        ));
    }

    /// `save_rotation_state` must take the crate's advisory credential-file lock
    /// on `rotation-state.toml` and hold it across stage-and-publish.
    ///
    /// The concurrency test above cannot see this on its own: a writer-unique
    /// staging name already prevents the torn publication, so the lock and the
    /// unique name mask each other there. This test observes the lock directly
    /// instead — it holds the very lock [`save_rotation_state`] must acquire and
    /// asserts that a concurrent save neither returns nor republishes the file
    /// while that lock is held. Without the lock the save completes immediately
    /// and this fails.
    #[test]
    fn save_rotation_state_blocks_until_the_rotation_state_lock_is_released() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        // Comfortably longer than an uncontended save, and far below the 10s
        // credential-lock deadline that the blocked writer is running against.
        const OBSERVE_WINDOW: Duration = Duration::from_millis(750);

        let log = TestLog::new("rotation_state_lock_is_held");
        let storage = TempDir::new().expect("create credentials storage directory");
        let config = CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let state_file = config.rotation_state_file().expect("resolve rotation-state.toml path");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("build test runtime");

        // Publish a baseline so "has it republished yet?" is answerable by bytes.
        let baseline = state_with_entries(0, 4);
        runtime
            .block_on(save_rotation_state(&config, &baseline))
            .expect("publish the baseline rotation state");
        let baseline_bytes = fs::read(&state_file).expect("read the baseline rotation state");

        let update = state_with_entries(1, 32);
        let update_bytes = toml::to_string_pretty(&update)
            .expect("serialize the updated rotation state")
            .into_bytes();
        assert_ne!(
            baseline_bytes, update_bytes,
            "the update must be distinguishable from the baseline for this test to mean anything"
        );

        // Hold exactly the lock that `save_rotation_state` must take.
        let guard = runtime
            .block_on(lock_credential_file(&state_file))
            .expect("hold the rotation-state lock");

        let returned = Arc::new(AtomicBool::new(false));
        let writer = {
            let config = config.clone();
            let returned = Arc::clone(&returned);
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("build writer runtime");
                let result = runtime.block_on(save_rotation_state(&config, &update));
                returned.store(true, Ordering::SeqCst);
                result
            })
        };

        std::thread::sleep(OBSERVE_WINDOW);
        assert!(
            !returned.load(Ordering::SeqCst),
            "save_rotation_state returned within {OBSERVE_WINDOW:?} while this test held the \
             rotation-state lock, so it never took that lock: its stage-and-publish window is not \
             serialized against other writers"
        );
        assert_eq!(
            fs::read(&state_file).expect("read rotation-state.toml while the lock is held"),
            baseline_bytes,
            "rotation-state.toml was republished while the rotation-state lock was held elsewhere"
        );

        drop(guard);

        writer
            .join()
            .expect("writer thread panicked")
            .expect("save_rotation_state must succeed once the lock is released");
        assert_eq!(
            fs::read(&state_file).expect("read the published rotation state"),
            update_bytes,
            "the rotation state published after the lock was released is not the writer's state"
        );

        log.append(format!(
            "save_rotation_state waited out a {OBSERVE_WINDOW:?} lock hold, then published {} bytes",
            update_bytes.len()
        ));
    }

    /// A stale `rotation-state.tmp` left behind by a crashed pre-fix writer must
    /// not wedge saves, and must not be adopted or clobbered.
    ///
    /// The old implementation staged into that one fixed path, so any process
    /// that died mid-save left the file behind forever — nothing prunes it
    /// (`cleanup_temp_dirs` only walks the separate `temp/` subdirectory). Every
    /// upgraded installation may therefore have one. Staging opens with
    /// `create_new`, so a fix that kept the shared staging name would fail every
    /// subsequent save with `AlreadyExists`; the writer-unique name is what makes
    /// the residue inert. This test is the one that discriminates that name while
    /// the lock is present.
    #[tokio::test]
    async fn save_rotation_state_is_not_wedged_by_stale_shared_staging_debris() {
        const RESIDUE: &str = "# debris from a writer that died mid-save\nstale = 1\n";

        let log = TestLog::new("rotation_state_stale_staging_debris");
        let storage = TempDir::new().expect("create credentials storage directory");
        let config = CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..CredentialsConfig::default()
        };
        let state_file = config.rotation_state_file().expect("resolve rotation-state.toml path");

        // Exactly the path the pre-fix implementation used: `with_extension("tmp")`.
        let stale = state_file.with_extension("tmp");
        async_fs::write(&stale, RESIDUE).await.expect("plant the stale staging file");

        let state = state_with_entries(0, 16);
        save_rotation_state(&config, &state)
            .await
            .expect("a stale rotation-state.tmp must not block saving rotation state");

        let published = fs::read_to_string(&state_file).expect("read the published rotation state");
        assert_eq!(
            published,
            toml::to_string_pretty(&state).expect("serialize rotation state"),
            "the published rotation state is not the state that was saved"
        );
        assert_eq!(
            fs::read_to_string(&stale).expect("the stale staging file must still be there"),
            RESIDUE,
            "the save adopted or clobbered the shared staging path instead of using its own"
        );

        log.append("a stale rotation-state.tmp neither blocked nor contaminated a save");
    }

    // =========================================================================
    // Concurrent `advance_and_save`
    // =========================================================================

    /// Two parallel launches must never be handed the same rotation index.
    ///
    /// [`advance_and_save`] is the round-robin selection path: every
    /// `ah agent start` calls it, and both call sites
    /// (`ah-cli/src/agent/credential_selection.rs:268` and `:320`) use the
    /// returned index to pick out of the *same* sorted account list. Two
    /// launches handed the same index therefore run against the same account,
    /// which is precisely what round-robin exists to avoid.
    ///
    /// The assertion is deliberately on the **returned** indices rather than on
    /// the published file. Serializing only the publication (as
    /// [`save_rotation_state`] does) leaves the load -> peek -> advance -> save
    /// window unguarded: concurrent callers read the same index, are each
    /// *returned* that index, and each then write the same successor. The file
    /// that lands is well-formed and parses cleanly, so nothing downstream can
    /// notice — the duplication is visible only in the values the callers got
    /// back.
    ///
    /// With `account_count == WRITERS`, a genuinely atomic implementation makes
    /// each round of `WRITERS` concurrent calls return each of `0..WRITERS`
    /// exactly once, in some order, regardless of interleaving: the calls are
    /// serialized, and `WRITERS` consecutive advances modulo `WRITERS` visit
    /// every residue. Anything else is a collision.
    ///
    /// Real OS threads with real file I/O are used deliberately: the race is in
    /// the file read-modify-write window, so a simulated interleaving would not
    /// reproduce it.
    #[test]
    fn concurrent_advance_and_save_never_hands_two_launches_the_same_index() {
        use std::collections::BTreeMap;

        const WRITERS: usize = 8;
        const ROUNDS: usize = 12;

        let log = TestLog::new("concurrent_advance_and_save");
        let storage = TempDir::new().expect("create credentials storage directory");
        let config = CredentialsConfig {
            storage_path: Some(storage.path().to_path_buf()),
            ..CredentialsConfig::default()
        };

        // `+ 1` for the coordinating thread, which releases each round and then
        // waits for it to complete before inspecting the round's results.
        let round_start = std::sync::Barrier::new(WRITERS + 1);
        let round_done = std::sync::Barrier::new(WRITERS + 1);
        // Per round, the indices handed out: index -> list of writer ids.
        let handed_out: std::sync::Mutex<BTreeMap<usize, Vec<usize>>> =
            std::sync::Mutex::new(BTreeMap::new());
        let failures: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let violations: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

        std::thread::scope(|scope| {
            for writer in 0..WRITERS {
                let config = &config;
                let round_start = &round_start;
                let round_done = &round_done;
                let handed_out = &handed_out;
                let failures = &failures;
                scope.spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("build writer runtime");
                    for _ in 0..ROUNDS {
                        round_start.wait();
                        match runtime.block_on(advance_and_save(
                            config,
                            &AgentSoftware::Claude,
                            WRITERS,
                        )) {
                            Ok(index) => handed_out
                                .lock()
                                .expect("record handed-out index")
                                .entry(index)
                                .or_default()
                                .push(writer),
                            Err(error) => failures.lock().expect("record failure").push(format!(
                                "writer {writer}: advance_and_save failed under concurrency: \
                                 {error}"
                            )),
                        }
                        round_done.wait();
                    }
                });
            }

            for round in 0..ROUNDS {
                round_start.wait();
                round_done.wait();

                let round_result = std::mem::take(
                    &mut *handed_out.lock().expect("inspect the round's handed-out indices"),
                );
                let duplicates: Vec<String> = round_result
                    .iter()
                    .filter(|(_, writers)| writers.len() > 1)
                    .map(|(index, writers)| format!("index {index} -> writers {writers:?}"))
                    .collect();
                if !duplicates.is_empty() {
                    violations.lock().expect("record violation").push(format!(
                        "round {round}: {WRITERS} concurrent advance_and_save calls over \
                         {WRITERS} accounts handed the same index to more than one caller, so \
                         those launches select the same account: {duplicates:?} (indices handed \
                         out this round: {:?})",
                        round_result.keys().collect::<Vec<_>>()
                    ));
                }
            }
        });

        let failures = failures.into_inner().expect("collect failures");
        assert!(
            failures.is_empty(),
            "concurrent advance_and_save calls failed: {failures:#?}"
        );

        let violations = violations.into_inner().expect("collect violations");
        assert!(
            violations.is_empty(),
            "advance_and_save is not atomic across its load-modify-save window; \
             {} of {ROUNDS} rounds handed out a duplicate index: {:#?}",
            violations.len(),
            violations
        );

        // Every call advanced the persisted index exactly once, so after
        // `ROUNDS * WRITERS` advances modulo `WRITERS` the state is back at 0.
        // A lost update would leave it short of that.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build runtime");
        let final_state = runtime
            .block_on(load_rotation_state(&config))
            .expect("load the final rotation state");
        assert_eq!(
            final_state.get_index(&AgentSoftware::Claude),
            (ROUNDS * WRITERS) % WRITERS,
            "the persisted rotation index does not reflect {} advances, so advances were lost",
            ROUNDS * WRITERS
        );

        log.append(format!(
            "{ROUNDS} rounds x {WRITERS} concurrent advance_and_save calls handed out \
             {WRITERS} distinct indices per round"
        ));
    }
}
