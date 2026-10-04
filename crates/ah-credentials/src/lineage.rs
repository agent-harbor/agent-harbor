// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-executor credential lineage and the AH-managed agent-home key (M1).
//!
//! `Credentials-Management.md §"AH-Managed Agent Homes and Subscription Token
//! Refresh"` keeps a persistent per-`(agent)` home so an agent's own token
//! rotation carries forward on **one** machine. This initiative extends that key
//! to per-`(agent, account, executor)`: each executor owns its own lineage and
//! never consumes another executor's rotating token.
//!
//! A [`LineageKey`] names one lineage. [`HomeStrategy`] chooses between an
//! **AH-managed** home (AH owns a profile dir, pre-accepts onboarding, keeps the
//! user's real HOME out of the write path) and the **reuse-user-home** option
//! (trades isolation for the agent's existing memory/config). The managed home
//! layout is `<ah_home>/agents/<agent>/<account>/<executor>` — the same
//! `agents/<agent>` root the rest of AH already uses, extended with the account
//! and executor dimensions so two executors sharing one account never share a
//! home.

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::kind::ExecutorId;
use crate::types::AgentSoftware;

/// A per-executor credential lineage key: `(agent, account, executor)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LineageKey {
    /// The agent software this lineage authenticates.
    pub agent: AgentSoftware,
    /// The credential account name.
    pub account: String,
    /// The executor that owns this lineage.
    pub executor: ExecutorId,
}

impl LineageKey {
    /// Construct a lineage key, validating the account name and executor id.
    pub fn new(
        agent: AgentSoftware,
        account: impl Into<String>,
        executor: ExecutorId,
    ) -> Result<Self> {
        let account = account.into();
        crate::validation::validate_account_name(&account)?;
        crate::validation::validate_agent_type(&agent)?;
        Ok(Self {
            agent,
            account,
            executor,
        })
    }

    /// The `agents/<agent>/<account>/<executor>` suffix common to every managed
    /// home for this lineage, relative to an AH home root.
    pub fn managed_home_suffix(&self) -> PathBuf {
        PathBuf::from("agents")
            .join(self.agent.cli_arg())
            .join(&self.account)
            .join(self.executor.as_str())
    }
}

/// How AH sources the agent home for a lineage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HomeStrategy {
    /// AH owns an isolated profile dir per `(agent, account, executor)`.
    #[default]
    Managed,
    /// Reuse the user's real HOME (trades isolation for existing memory/config).
    ReuseUserHome,
}

/// The AH-managed agent home for a lineage:
/// `<ah_home>/agents/<agent>/<account>/<executor>`.
///
/// This is the per-`(agent, account, executor)` key extension: the executor
/// segment guarantees two executors that share one account get distinct homes,
/// so an executor never inherits another executor's rotating-token projection.
pub fn managed_agent_home(ah_home: &Path, key: &LineageKey) -> PathBuf {
    ah_home.join(key.managed_home_suffix())
}

/// Resolve the agent home for a lineage under the chosen [`HomeStrategy`].
///
/// * [`HomeStrategy::Managed`] → [`managed_agent_home`] under `ah_home`.
/// * [`HomeStrategy::ReuseUserHome`] → the user's real HOME as-is (the
///   reuse-user-home option, retained from the prior per-`(agent)` model).
pub fn resolve_agent_home(
    strategy: HomeStrategy,
    ah_home: &Path,
    user_home: &Path,
    key: &LineageKey,
) -> PathBuf {
    match strategy {
        HomeStrategy::Managed => managed_agent_home(ah_home, key),
        HomeStrategy::ReuseUserHome => user_home.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CredentialsConfig;
    use crate::kind::CredentialKind;
    use crate::storage;

    fn test_config(dir: &Path) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(dir.to_path_buf()),
            ..Default::default()
        }
    }

    #[test]
    fn managed_home_key_is_per_agent_account_executor() {
        let ah_home = Path::new("/ah");
        let exec_a = ExecutorId::new("laptop-a").unwrap();
        let exec_b = ExecutorId::new("ci-b").unwrap();

        let key_a =
            LineageKey::new(AgentSoftware::Claude, "work".to_string(), exec_a.clone()).unwrap();
        let key_b =
            LineageKey::new(AgentSoftware::Claude, "work".to_string(), exec_b.clone()).unwrap();

        let home_a = managed_agent_home(ah_home, &key_a);
        let home_b = managed_agent_home(ah_home, &key_b);

        // Same (agent, account), different executor => distinct homes.
        assert_ne!(home_a, home_b);
        assert_eq!(home_a, Path::new("/ah/agents/claude/work/laptop-a"));
        assert_eq!(home_b, Path::new("/ah/agents/claude/work/ci-b"));

        // reuse-user-home option is retained and bypasses the managed layout.
        let user_home = Path::new("/home/alice");
        assert_eq!(
            resolve_agent_home(HomeStrategy::ReuseUserHome, ah_home, user_home, &key_a),
            user_home
        );
    }

    /// M1 verification: a rotating-token credential is stored per executor and a
    /// second executor never consumes another's live token, while a static-key
    /// credential remains a single shared object. Both halves are asserted.
    #[tokio::test]
    async fn test_rotating_token_scoped_per_executor_never_cross_applied() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = test_config(tmp.path());
        let agent = AgentSoftware::Claude;
        let account = "work";

        let exec_a = ExecutorId::new("executor-a").unwrap();
        let exec_b = ExecutorId::new("executor-b").unwrap();

        // ---- Half 1: rotating tokens are isolated per executor. ----
        let token_a = br#"{"access_token":"live-token-A","refresh_token":"ra"}"#;
        let token_b = br#"{"access_token":"live-token-B","refresh_token":"rb"}"#;

        let path_a = storage::write_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::RotatingToken,
            Some(&exec_a),
            false,
            token_a,
        )
        .await
        .expect("write executor A rotating token");
        let path_b = storage::write_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::RotatingToken,
            Some(&exec_b),
            false,
            token_b,
        )
        .await
        .expect("write executor B rotating token");

        // The two executors' rotating tokens live at different paths...
        assert_ne!(
            path_a, path_b,
            "rotating tokens for two executors must not share a path"
        );

        // ...and each executor reads back ONLY its own live token, never the
        // other executor's. This is the security property: B can never name A's
        // file, so B can never consume A's live rotating token.
        let read_b = storage::read_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::RotatingToken,
            Some(&exec_b),
            false,
        )
        .await
        .expect("read executor B rotating token");
        assert_eq!(read_b, token_b.to_vec());
        assert_ne!(
            read_b,
            token_a.to_vec(),
            "executor B must never resolve executor A's live rotating token"
        );

        let read_a = storage::read_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::RotatingToken,
            Some(&exec_a),
            false,
        )
        .await
        .expect("read executor A rotating token");
        assert_eq!(read_a, token_a.to_vec());

        // A rotating-token lookup with no executor is refused outright — it must
        // never silently fall back to a shared/cross-executor object.
        let no_executor = storage::scoped_credential_file_path(
            &config,
            account,
            &agent,
            CredentialKind::RotatingToken,
            None,
            false,
        );
        assert!(
            matches!(no_executor, Err(crate::Error::ScopeViolation(_))),
            "an executor-scoped kind must reject a lookup without an executor id"
        );

        // ---- Half 2: a static key is a single shared object for the fleet. ----
        let api_key = br#"{"api_key":"sk-shared-fleet-key"}"#;
        storage::write_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::StaticKey,
            None,
            false,
            api_key,
        )
        .await
        .expect("write shared static key");

        // Every executor resolves the SAME shared path (executor arg ignored).
        let shared_from_a = storage::scoped_credential_file_path(
            &config,
            account,
            &agent,
            CredentialKind::StaticKey,
            Some(&exec_a),
            false,
        )
        .unwrap();
        let shared_from_b = storage::scoped_credential_file_path(
            &config,
            account,
            &agent,
            CredentialKind::StaticKey,
            Some(&exec_b),
            false,
        )
        .unwrap();
        let shared_no_exec = storage::scoped_credential_file_path(
            &config,
            account,
            &agent,
            CredentialKind::StaticKey,
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            shared_from_a, shared_from_b,
            "a static key is one shared object, identical for every executor"
        );
        assert_eq!(shared_from_a, shared_no_exec);

        // And it reads back identically regardless of which executor asks.
        let read_shared_a = storage::read_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::StaticKey,
            Some(&exec_a),
            false,
        )
        .await
        .expect("read shared static key from A");
        let read_shared_b = storage::read_scoped_credential(
            &config,
            account,
            &agent,
            CredentialKind::StaticKey,
            Some(&exec_b),
            false,
        )
        .await
        .expect("read shared static key from B");
        assert_eq!(read_shared_a, api_key.to_vec());
        assert_eq!(
            read_shared_a, read_shared_b,
            "both executors must see the one shared static key"
        );

        // The shared static object must NOT live under any executor subtree.
        assert!(
            !shared_from_a.to_string_lossy().contains("executors"),
            "a shared kind must not be stored under a per-executor path"
        );
        // The rotating objects MUST live under a per-executor subtree.
        assert!(path_a.to_string_lossy().contains("executor-a"));
        assert!(path_b.to_string_lossy().contains("executor-b"));
    }
}
