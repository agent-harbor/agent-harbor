// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch side of durable session-to-account affinity (`RAR-AREQ6`,
//! milestone `RAR4`).
//!
//! `ah agent start` is the process that turns a session into a running agent
//! for every path: a fresh launch, the continuation the REST resume machinery
//! performs when `Session::deliver` wakes a `Dormant` session, a session
//! restored after a daemon or host crash, and the continuation on a `switch-os`
//! target. When the launch knows its session (`--session-id` /
//! `AH_SESSION_ID`) and the daemon's session registry is reachable, this module:
//!
//! 1. reads the **live per-account session counts** so launch-time selection
//!    scores accounts by their real load
//!    (`AccountCandidate::concurrent_sessions`);
//! 2. for a session that is already bound — a continuation — re-binds its
//!    persisted `associated_account` through
//!    [`ah_local_db::resume_session_account_affinity`] (moving a `Dormant`
//!    session to `Resuming`), never re-running stateless selection while that
//!    account is available, and falling back strictly inside the session's
//!    persisted repository LLM policy otherwise
//!    (`SessionAccountSwitched(reason = "resume_account_unavailable")`);
//! 3. narrows the launch's account choices — the account resolution, the
//!    proxy's permitted accounts and its switching alternates — by that
//!    persisted (cumulative) policy;
//! 4. records the binding of a session's first launch, and the cumulative
//!    history/policy of a continuation, on its row; and
//! 5. completes `Resuming` → `Live` once the launch's credentials are in place.
//!
//! Every step is best-effort with respect to the registry's *presence* (a
//! launch outside any daemon has no registry and behaves as before), but not
//! with respect to policy: a continuation whose persisted account and permitted
//! alternates are all unavailable fails closed.

use std::path::{Path, PathBuf};

use ah_credentials::config::EffectiveRepoLlmPolicy;
use ah_credentials::routing::ConfiguredAccount;
use ah_credentials::{
    Account, AccountStatus, AgentSoftware, CredentialsConfig, LimitSnapshotSource,
    LiveSessionCounts, StoreLimitSnapshots,
};
use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
use ah_local_db::{
    Database, LIVE_ACCOUNT_SESSION_STATUSES, ResumeAccountCandidate, ResumedAccountBinding,
    SessionEventStore, SessionRecord, SessionStore, TenantContext,
};
use anyhow::{Context, Result};
use tracing::{debug, info, warn};

/// The daemon session registry as one launch sees it.
pub struct LaunchAccountAffinity {
    db: Option<Database>,
    tenant: TenantContext,
    session_id: Option<String>,
}

impl LaunchAccountAffinity {
    /// A launch with no session registry (no daemon database, or no known
    /// session): every operation is a no-op.
    pub fn detached() -> Self {
        Self {
            db: None,
            tenant: TenantContext::default(),
            session_id: None,
        }
    }

    /// Open the daemon session registry at `db_path` when it exists. A missing
    /// or unreadable database yields a detached view (logged), never a launch
    /// failure: affinity is preserved where a registry records it.
    pub async fn open(db_path: Option<&Path>, session_id: Option<&str>) -> Self {
        let Some(path) = db_path.filter(|path| path.is_file()) else {
            return Self::detached();
        };
        match Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default()).await {
            Ok(db) => Self {
                db: Some(db),
                tenant: TenantContext::default(),
                session_id: session_id.map(str::to_owned),
            },
            Err(error) => {
                warn!(
                    path = %path.display(),
                    "Could not open the daemon session registry; launching without live \
                     account counts or persisted account affinity: {error}"
                );
                Self::detached()
            }
        }
    }

    /// The daemon database path this launch would read, resolved while the
    /// launcher's environment still names it (the workload environment later
    /// loses `AH_HOME` / `AH_DAEMON_DB_PATH`).
    pub fn daemon_db_path() -> Option<PathBuf> {
        Database::default_daemon_path().ok()
    }

    fn store(&self) -> Option<SessionStore> {
        self.db.as_ref().map(|db| SessionStore::for_database(db, &self.tenant))
    }

    /// The session's persisted row, when the registry records it.
    pub async fn record(&self) -> Option<SessionRecord> {
        let (store, session_id) = (self.store()?, self.session_id.as_deref()?);
        match store.get(session_id).await {
            Ok(record) => record,
            Err(error) => {
                warn!(
                    session_id,
                    "Could not read the session's persisted record: {error}"
                );
                None
            }
        }
    }

    /// Live sessions per account, excluding this session's own slot (a
    /// continuation must not count against the account it is re-binding).
    pub async fn live_session_counts(&self, own: Option<&SessionRecord>) -> LiveSessionCounts {
        let Some(store) = self.store() else {
            return LiveSessionCounts::new();
        };
        let mut counts = match store.live_account_session_counts().await {
            Ok(counts) => counts,
            Err(error) => {
                warn!("Could not read live per-account session counts: {error}");
                return LiveSessionCounts::new();
            }
        };
        if let Some(own) =
            own.filter(|own| LIVE_ACCOUNT_SESSION_STATUSES.contains(&own.status.as_str()))
        {
            if let Some(count) =
                own.associated_account.as_ref().and_then(|account| counts.get_mut(account))
            {
                *count = count.saturating_sub(1);
            }
        }
        debug!(
            ?counts,
            "Live per-account session counts for account selection"
        );
        counts
    }

    /// The accounts' usage windows: the latest rows of the account limits
    /// store in the daemon database (`specs/Account-Limits-Dashboard.md`,
    /// milestone AL9), which launch-time selection scores. Empty without a
    /// database, or when the read fails (logged): selection then works as it
    /// does with no telemetry, never fails the launch.
    pub async fn limit_snapshots(&self) -> StoreLimitSnapshots {
        let Some(db) = self.db.as_ref() else {
            return StoreLimitSnapshots::default();
        };
        let store = ah_local_db::AccountLimitStore::new(db.pool());
        match StoreLimitSnapshots::load(&store, ah_local_db::DEFAULT_TENANT_ID).await {
            Ok(snapshots) => snapshots,
            Err(error) => {
                warn!("Could not read the account limits store for account selection: {error}");
                StoreLimitSnapshots::default()
            }
        }
    }

    /// Re-bind a continuation's persisted account (see the module docs).
    /// `None` when the session has no persisted binding (a first launch).
    pub async fn rebind_continuation(
        &self,
        record: &SessionRecord,
        credentials_config: &CredentialsConfig,
        agent: &AgentSoftware,
        live: &LiveSessionCounts,
        limits: &dyn LimitSnapshotSource,
    ) -> Result<Option<ResumedAccountBinding>> {
        if record.associated_account.is_none() {
            return Ok(None);
        }
        let (Some(store), Some(db)) = (self.store(), self.db.as_ref()) else {
            return Ok(None);
        };
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        let accounts: Vec<Account> = match registry.load().await {
            Ok(()) => registry.accounts_for_agent(agent).await,
            Err(_) => Vec::new(),
        };
        let candidates: Vec<ResumeAccountCandidate> = accounts
            .iter()
            .map(|account| ResumeAccountCandidate {
                account: account.name.clone(),
                provider: provider_of(account),
                usable: account.status == AccountStatus::Active,
            })
            .collect();
        let rotation = ah_credentials::load_rotation_state(credentials_config)
            .await
            .unwrap_or_default();
        let events = SessionEventStore::new(db.pool());
        let binding = ah_local_db::resume_session_account_affinity(
            &store,
            &events,
            ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
            &record.id,
            &candidates,
            |permitted: &[ResumeAccountCandidate]| {
                let names: Vec<String> = permitted.iter().map(|c| c.account.clone()).collect();
                ah_credentials::select_permitted_fallback(
                    &accounts,
                    &names,
                    live,
                    limits,
                    &rotation,
                    agent,
                    chrono::Utc::now(),
                )
            },
            now_ms(),
        )
        .await
        .with_context(|| {
            format!(
                "Cannot re-bind session {} to its persisted LLM account",
                record.id
            )
        })?;
        match &binding.switched_from {
            Some(previous) => warn!(
                session_id = %record.id,
                previous = %previous,
                account = %binding.account,
                "The session's persisted account is unavailable; resuming on a permitted \
                 alternate (cold prompt cache)"
            ),
            None => info!(
                session_id = %record.id,
                account = %binding.account,
                "Re-binding the session's persisted account (prompt-cache affinity)"
            ),
        }
        Ok(Some(binding))
    }

    /// Record the launch's binding and policy on the session row: the first
    /// binding of a fresh session, or — for a continuation — the cumulative
    /// history and narrowed policy (the binding itself was recorded by
    /// [`Self::rebind_continuation`]).
    pub async fn record_launch(
        &self,
        record: &SessionRecord,
        account: &Account,
        policy: Option<&EffectiveRepoLlmPolicy>,
    ) -> Result<()> {
        let Some(store) = self.store() else {
            return Ok(());
        };
        let current = store
            .account_affinity(&record.id)
            .await
            .context("reading the session's account affinity")?
            .unwrap_or_else(|| record.account_affinity());
        let updated = launch_affinity(current, account, provider_of(account), policy, now_ms());
        store
            .record_account_affinity(&record.id, &updated)
            .await
            .context("recording the session's account binding")?;
        Ok(())
    }

    /// Record the remote LLM proxy host's account `account` of `agent` as
    /// the session's associated account when the session has none yet
    /// (`RAR-AREQ6`; `specs/Remote-LLM-Proxy-Account-Selection.md`
    /// § Affinity). A later proxy-side switch is not mirrored here; the
    /// proxy's own affinity record follows it.
    pub async fn record_remote_launch(
        &self,
        record: &SessionRecord,
        account: &str,
        agent: AgentSoftware,
    ) -> Result<()> {
        let account = Account::new(account.to_string(), agent);
        self.record_launch(record, &account, None).await
    }

    /// Complete `Resuming` → `Live` for a continuation this launch resumed.
    pub async fn mark_live(&self, session_id: &str) {
        let Some(store) = self.store() else {
            return;
        };
        match ah_local_db::mark_resumed_session_live(&store, session_id).await {
            Ok(true) => info!(session_id, "Resumed session is Live"),
            Ok(false) => debug!(session_id, "Session was not Resuming; status left as is"),
            Err(error) => warn!(
                session_id,
                "Could not mark the resumed session Live: {error}"
            ),
        }
    }
}

/// The upstream provider of a stored account (`anthropic`, `openai`, ...).
pub fn provider_of(account: &Account) -> Option<String> {
    ConfiguredAccount::from_account(account).provider.map(|p| p.id().to_string())
}

/// Whether a session's persisted policy permits `account`.
pub fn persisted_permits(persisted: Option<&SessionAccountAffinity>, account: &Account) -> bool {
    persisted
        .is_none_or(|affinity| affinity.permits(&account.name, provider_of(account).as_deref()))
}

/// Whether a session's persisted policy restricts anything (so ambient,
/// unregistered credentials cannot stand in for a permitted account).
pub fn persisted_restricts(persisted: Option<&SessionAccountAffinity>) -> bool {
    persisted.is_some_and(|affinity| {
        affinity.effective_allowed_accounts.is_some()
            || affinity.effective_allowed_providers.is_some()
    })
}

/// The affinity a launch records: `current` with the launch's account bound
/// (as its first binding when it has none) and the launch's repository policy
/// folded in cumulatively — history exposure only grows, allow-lists only
/// narrow.
pub fn launch_affinity(
    mut current: SessionAccountAffinity,
    account: &Account,
    provider: Option<String>,
    policy: Option<&EffectiveRepoLlmPolicy>,
    at_ms: u64,
) -> SessionAccountAffinity {
    if current.associated_account.is_none() {
        current.bind(
            account.name.clone(),
            provider,
            AccountLineageReason::Initial,
            at_ms,
        );
    }
    let Some(policy) = policy else {
        return current;
    };
    for repository in &policy.governed_repositories {
        if !current.history_exposed_repositories.contains(repository) {
            current.history_exposed_repositories.push(repository.clone());
        }
    }
    if policy.providers_restricted {
        current.effective_allowed_providers = Some(match current.effective_allowed_providers {
            Some(previous) => previous
                .into_iter()
                .filter(|p| policy.allowed_providers.iter().any(|q| q.eq_ignore_ascii_case(p)))
                .collect(),
            None => policy.allowed_providers.clone(),
        });
    }
    if policy.restricts() {
        current.effective_allowed_accounts = Some(match current.effective_allowed_accounts {
            Some(previous) => {
                previous.into_iter().filter(|token| policy.permits_token(token)).collect()
            }
            None => policy.allowed_accounts.clone(),
        });
    }
    current
}

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_affinity_binds_first_launch_and_accumulates_history() {
        let account = Account::new("corp".to_string(), AgentSoftware::Claude);
        let first = launch_affinity(
            SessionAccountAffinity::default(),
            &account,
            Some("anthropic".to_string()),
            None,
            10,
        );
        assert_eq!(first.associated_account.as_deref(), Some("corp"));
        assert_eq!(first.account_lineage.len(), 1);
        // A continuation keeps its binding.
        let mut bound = first.clone();
        bound.history_exposed_repositories = vec!["repo-a".to_string()];
        let other = Account::new("other".to_string(), AgentSoftware::Claude);
        let again = launch_affinity(bound, &other, None, None, 20);
        assert_eq!(again.associated_account.as_deref(), Some("corp"));
        assert_eq!(
            again.history_exposed_repositories,
            vec!["repo-a".to_string()]
        );
        assert!(persisted_permits(None, &other));
        assert!(!persisted_restricts(Some(&again)));
    }
}
