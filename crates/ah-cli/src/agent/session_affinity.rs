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
//!    (`SessionAccountSwitched(reason = "resume_account_unavailable")`). A
//!    session that is no longer `Live` starts a new agent on the account, a
//!    new binding: its persisted account is then available only below its
//!    concurrency bound and when the admission stage does not refuse it, and
//!    the fallback chooses through that stage (the fail-safe cap holds at
//!    every binding path);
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
    Account, AccountStatus, AgentSoftware, CredentialsConfig, LaunchClass, LimitSnapshotSource,
    LiveSessionCounts, SelectionStrategy, StoreLimitSnapshots,
};
use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
use ah_local_db::{
    Database, LIVE_ACCOUNT_SESSION_STATUSES, ResumeAccountCandidate, ResumedAccountBinding,
    SessionRecord,
};
use anyhow::{Context, Result};
use tracing::{debug, info, warn};

/// The daemon session registry as one launch sees it.
///
/// On a SQLite host the launch reads and writes the daemon database itself
/// (`db`). On a hub whose state is in PostgreSQL the file holds no registry:
/// every operation goes to the daemon as a named registry operation (`hub`),
/// a read fails at once when none answers, and only the blind records queue
/// (`specs/Auto-Daemonization.md` § "Work that runs once per host").
pub struct LaunchAccountAffinity {
    db: Option<Database>,
    hub: Option<crate::run_sessions::RunSessions>,
    session_id: Option<String>,
}

/// A launch's account binding that a hub's daemon did not record (none
/// answered, or it failed): the store's check against the session's
/// governing data sources (SDS7) was not made, so the launch must not run
/// ([`binding_error_refuses_launch`]).
#[derive(Debug)]
pub struct BindingUncheckedOnHub(pub String);

impl std::fmt::Display for BindingUncheckedOnHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the session's account binding could not be checked against its data sources on \
             this hub: {}",
            self.0
        )
    }
}

impl std::error::Error for BindingUncheckedOnHub {}

/// Whether a failure to record a launch's account binding refuses the
/// launch: the governing data sources refused the account (SDS7), or on a
/// hub the binding could not be recorded, so their check was not made. Any
/// other failure (the file on a SQLite host could not be written) is
/// degraded bookkeeping, and the launch goes on.
pub fn binding_error_refuses_launch(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ah_local_db::Error>(),
            Some(ah_local_db::Error::DataSourcePolicy(_))
        ) || cause.downcast_ref::<BindingUncheckedOnHub>().is_some()
    })
}

/// The run id a launch's registry handle is opened under: its operations
/// name their session themselves.
const AFFINITY_RUN_ID: &str = "launch-affinity";

impl LaunchAccountAffinity {
    /// A launch with no session registry (no daemon database, or no known
    /// session): every operation is a no-op.
    pub fn detached() -> Self {
        Self {
            db: None,
            hub: None,
            session_id: None,
        }
    }

    /// The registry through the daemon, on a hub (`hub`, from
    /// [`crate::run_sessions::RunSessions::registry_handle`]).
    fn through_daemon(hub: crate::run_sessions::RunSessions, session_id: Option<&str>) -> Self {
        Self {
            db: None,
            hub: Some(hub),
            session_id: session_id.map(str::to_owned),
        }
    }

    /// [`Self::open`] on a hub, through `route` in place of the daemon the
    /// environment names (tests).
    #[cfg(test)]
    pub(crate) fn on_hub_through(
        db_path: &Path,
        session_id: Option<&str>,
        route: crate::session_write::SessionWriteRoute,
    ) -> Self {
        match crate::run_sessions::RunSessions::registry_handle_with(
            db_path,
            session_id.unwrap_or(AFFINITY_RUN_ID),
            route,
        ) {
            Some(hub) => Self::through_daemon(hub, session_id),
            None => Self::detached(),
        }
    }

    /// Perform a registry operation where this launch's registry is: the
    /// daemon on a hub, the file on a SQLite host. `None` when the launch has
    /// no registry.
    async fn registry(
        &self,
        op: crate::session_write::RegistryOp,
    ) -> Option<crate::run_sessions::RegistryAnswer> {
        use crate::run_sessions::RegistryAnswer;
        if let Some(hub) = &self.hub {
            return Some(hub.registry(op).await);
        }
        let db = self.db.as_ref()?;
        Some(RegistryAnswer::of_reply(
            crate::daemon::session_writer::execute_registry(db, op).await,
        ))
    }

    /// A registry read decoded as `T`: `Err` with why when it was not
    /// performed or did not decode, `Ok(None)` when the launch has no
    /// registry.
    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        op: crate::session_write::RegistryOp,
    ) -> Result<Option<T>> {
        use crate::run_sessions::RegistryAnswer;
        match self.registry(op).await {
            None => Ok(None),
            Some(RegistryAnswer::Value(value)) => serde_json::from_value(value)
                .map(Some)
                .context("the registry's answer did not decode"),
            Some(RegistryAnswer::Queued) => Err(anyhow::anyhow!("a read cannot be queued")),
            Some(answer) => Err(answer.error().unwrap_or_else(|| anyhow::anyhow!("{answer:?}"))),
        }
    }

    /// The latest values of every account-limit window in the registry's
    /// database.
    async fn latest_limit_windows(&self) -> Result<Option<Vec<ah_account_limits::WindowValues>>> {
        self.read(crate::session_write::RegistryOp::LatestLimitWindows).await
    }

    /// Whether the launch has a registry at all.
    fn has_registry(&self) -> bool {
        self.db.is_some() || self.hub.is_some()
    }

    /// Open the daemon session registry at `db_path` when it exists. A missing
    /// or unreadable database yields a detached view (logged), never a launch
    /// failure: affinity is preserved where a registry records it.
    pub async fn open(db_path: Option<&Path>, session_id: Option<&str>) -> Self {
        // A hub whose state is in PostgreSQL: the daemon's registry, never the
        // file (which holds none of it there, and may not exist).
        if let Some(hub) = db_path.and_then(|path| {
            crate::run_sessions::RunSessions::registry_handle(
                path,
                session_id.unwrap_or(AFFINITY_RUN_ID),
            )
        }) {
            return Self::through_daemon(hub, session_id);
        }
        let Some(path) = db_path.filter(|path| path.is_file()) else {
            return Self::detached();
        };
        // Bounded like the launch's other optional opens: a database held by
        // another process's migration must not stop the agent from starting
        // (`crate::run_sessions::LAUNCH_DATABASE_LOCK_WAIT`).
        match Database::open_sqlite_path_with_migration_lock_wait(
            path,
            // RA-M1b S2: the launch reads the registry while it chooses an
            // account and then runs for hours; it keeps no connection while
            // idle, so an idle session holds no descriptor on the file.
            &ah_local_db::PoolConfig {
                min_connections: 0,
                idle_timeout: Some(5),
                ..ah_local_db::PoolConfig::default()
            },
            ah_local_db::MigrationLockWait::AtMost(crate::run_sessions::launch_database_lock_wait()),
        )
        .await
        {
            Ok(db) => Self {
                db: Some(db),
                hub: None,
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

    /// The session's persisted row, when the registry records it.
    pub async fn record(&self) -> Option<SessionRecord> {
        let session_id = self.session_id.as_deref()?;
        match self
            .read::<Option<SessionRecord>>(crate::session_write::RegistryOp::Get {
                session_id: session_id.to_string(),
            })
            .await
        {
            Ok(record) => record.flatten(),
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
        let mut counts = match self
            .read::<LiveSessionCounts>(crate::session_write::RegistryOp::LiveAccountSessionCounts)
            .await
        {
            Ok(Some(counts)) => counts,
            Ok(None) => return LiveSessionCounts::new(),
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

    /// Add to `counts` (this device's live sessions per account name of
    /// `agent`) the sessions other devices report for the same accounts
    /// (`specs/Vault-Account-Credentials-Operations.md` § Selection and limits
    /// per account, decision Q86): the latest current `load` report of each
    /// other reporter in the account limits store, which the AL16 sync keeps
    /// (the remote proxy reports its capture sessions there). This device's
    /// own reports are left out: its count is live. Nothing is added without
    /// a database, or when the read fails (logged); load never refuses.
    pub async fn add_other_devices_load(
        &self,
        counts: &mut LiveSessionCounts,
        agent: AgentSoftware,
    ) {
        let rows = match self.latest_limit_windows().await {
            Ok(Some(rows)) => rows,
            Ok(None) => return,
            Err(error) => {
                warn!("Could not read other devices' load for account selection: {error}");
                return;
            }
        };
        let own = crate::daemon::account_limits_import::daemon_device_id().ok();
        let reports: Vec<ah_account_limits::LoadReport> = rows
            .iter()
            .filter_map(|row| {
                ah_account_limits::LoadReport::of_row(
                    &row.account_id,
                    row.window_kind.as_str(),
                    &row.scope,
                    row.used,
                    row.observed_at_ms,
                    &row.device_id,
                )
            })
            .collect();
        let load = ah_account_limits::other_devices_load(
            &reports,
            |report| own.as_deref().is_some_and(|own| report.reporter == own),
            chrono::Utc::now().timestamp_millis(),
        );
        let prefix = format!("{}:", agent.cli_arg());
        for (account_id, sessions) in load {
            if let Some(name) = account_id.strip_prefix(&prefix) {
                *counts.entry(name.to_string()).or_insert(0) += sessions;
            }
        }
        debug!(
            ?counts,
            "Live per-account session counts with other devices' load"
        );
    }

    /// The accounts' usage windows: the latest rows of the account limits
    /// store in the daemon database (`specs/Account-Limits-Dashboard.md`,
    /// milestone AL9), which launch-time selection scores. Empty without a
    /// database, or when the read fails (logged): selection then works as it
    /// does with no telemetry, never fails the launch.
    pub async fn limit_snapshots(&self) -> StoreLimitSnapshots {
        match self.latest_limit_windows().await {
            Ok(Some(windows)) => StoreLimitSnapshots::from_windows(windows),
            Ok(None) => StoreLimitSnapshots::default(),
            Err(error) => {
                warn!("Could not read the account limits store for account selection: {error}");
                StoreLimitSnapshots::default()
            }
        }
    }

    /// Re-bind a continuation's persisted account (see the module docs).
    /// `None` when the session has no persisted binding (a first launch).
    ///
    /// The persisted account is kept without a bound only while the session
    /// is `Live` on it ([`session_is_live`]; `MAS-INV5`). A session that is
    /// not (a `Dormant` one, or one `Session::deliver` has just reserved as
    /// `Resuming`) starts a new agent on it, which is a new binding: its
    /// affinity is a preference, like a task hint (rule 2 of
    /// `specs/Credentials-Management.md` § Accounts known to be at a limit),
    /// kept only below the account's concurrency bound when the admission
    /// stage does not refuse it
    /// ([`crate::agent::credential_selection::implicit_choice_refusal`]).
    /// Otherwise the continuation chooses among the accounts its persisted
    /// policy permits through the admission-aware scored selection
    /// ([`crate::agent::credential_selection::select_credential_with_admission`]),
    /// as an interactive launch, as the launcher's account resolution does:
    /// an account with room when there is one, else the gate's override or
    /// the logged `cap_override`, which may keep the persisted account.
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
        if !self.has_registry() {
            return Ok(None);
        }
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        let accounts: Vec<Account> = match registry.load().await {
            Ok(()) => registry.accounts_for_agent(agent).await,
            Err(_) => Vec::new(),
        };
        // FC10: affinity does not keep a session on an account known to be at
        // a limit while another active account is not: such an account is not
        // usable for this re-binding, so the resume falls back (inside the
        // persisted policy) and records the switch. When every active account
        // is at a limit, none is free and the session keeps its own.
        // Rule 6: an account this host cannot launch (signed out, not stored
        // here, held by the remote proxy, ...) is neither usable nor counted
        // as free, so a session is never re-bound to it, and one on a full
        // account does not fall back to it.
        let now = chrono::Utc::now();
        let (launchable, _) = crate::agent::account_resolution::launch_usable_accounts(
            credentials_config,
            accounts.clone(),
        )
        .await;
        let active = |account: &Account| {
            account.status == AccountStatus::Active
                && launchable.iter().any(|usable| usable.name == account.name)
        };
        let at_limit =
            |account: &Account| limits.account_limits(account).limited_until(now).is_some();
        let any_free = accounts.iter().any(|account| active(account) && !at_limit(account));
        let usable = |account: &Account| active(account) && !(any_free && at_limit(account));
        let persisted_policy = record.account_affinity();
        let permitted = |account: &Account| {
            persisted_policy.permits(&account.name, provider_of(account).as_deref())
        };

        // The fail-safe cap holds at every path that binds a new session
        // (`specs/Credentials-Management.md` § Five-hour admission, "Every
        // binding path"): only a session still Live on its account keeps it
        // at any load and whatever the gate says.
        let persisted = accounts
            .iter()
            .find(|account| record.associated_account.as_deref() == Some(account.name.as_str()));
        let keeps_persisted = match persisted {
            Some(account) if usable(account) && permitted(account) => {
                if session_is_live(record) {
                    true
                } else {
                    let refusal = crate::agent::credential_selection::implicit_choice_refusal(
                        credentials_config,
                        agent,
                        account,
                        live,
                        limits,
                        LaunchClass::Interactive,
                    )
                    .await
                    .context("deciding whether the resumed session may keep its account")?;
                    if let Some(refusal) = refusal {
                        info!(
                            session_id = %record.id,
                            account = %account.name,
                            ?refusal,
                            "The resumed session is no longer live and its persisted account \
                             cannot take a new session; choosing through the selection"
                        );
                    }
                    refusal.is_none()
                }
            }
            _ => false,
        };
        // Otherwise the admission-aware selection chooses among the accounts
        // the persisted policy permits, the persisted one included, so that
        // with no account with room the outcome of `OD-25` (the gate's
        // override, else `cap_override`) decides and may keep it.
        let choice: Option<String> = if keeps_persisted {
            None
        } else {
            let choosable: Vec<Account> = accounts
                .iter()
                .filter(|account| active(account) && permitted(account))
                .cloned()
                .collect();
            if choosable.is_empty() {
                None
            } else {
                let mut config = credentials_config.clone();
                config.selection_strategy = SelectionStrategy::Balanced;
                let selected =
                    crate::agent::credential_selection::select_credential_with_admission(
                        &config,
                        agent,
                        &choosable,
                        None,
                        live,
                        limits,
                        LaunchClass::Interactive,
                    )
                    .await
                    .with_context(|| {
                        format!(
                            "Cannot choose an account for the continuation of session {}",
                            record.id
                        )
                    })?;
                Some(selected.account.name)
            }
        };
        // The store keeps the persisted account when it is usable and falls
        // back otherwise: with a choice made, the chosen account is the only
        // usable one, so the store binds exactly it (the persisted account
        // with no switch, or the alternate with `resume_account_unavailable`).
        let candidates: Vec<ResumeAccountCandidate> = accounts
            .iter()
            .map(|account| ResumeAccountCandidate {
                account: account.name.clone(),
                provider: provider_of(account),
                usable: match &choice {
                    Some(chosen) => &account.name == chosen,
                    None => usable(account),
                },
            })
            .collect();
        // One transaction where the registry is (the daemon's store on a hub):
        // it re-reads the row, keeps the persisted account when usable and
        // binds the launcher's choice otherwise. It is never queued
        // (`RegistryOp::fails_fast`).
        let binding: ResumedAccountBinding = self
            .read::<ResumedAccountBinding>(
                crate::session_write::RegistryOp::ResumeAccountAffinity {
                    session_id: record.id.clone(),
                    candidates,
                    choice,
                    at_ms: now_ms(),
                },
            )
            .await
            .and_then(|binding| binding.context("the launch has no session registry"))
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
        governing: &[ah_domain_types::DataSourceGovernance],
    ) -> Result<()> {
        if !self.has_registry() {
            return Ok(());
        }
        // The current affinity, else the one on the row the launch read. A
        // hub's daemon that no longer answers fails the read at once, and the
        // binding is then computed over the row read moments ago and queued.
        let current = match self
            .read::<Option<SessionAccountAffinity>>(
                crate::session_write::RegistryOp::AccountAffinity {
                    session_id: record.id.clone(),
                },
            )
            .await
        {
            Ok(current) => current.flatten(),
            Err(why) if self.hub.is_some() => {
                debug!(session_id = %record.id, "binding over the row read at launch: {why}");
                None
            }
            Err(why) => return Err(why).context("reading the session's account affinity"),
        }
        .unwrap_or_else(|| record.account_affinity());
        let mut updated = launch_affinity(current, account, provider_of(account), policy, now_ms());
        // SDS7: the directories granted at launch join the governing set; the
        // store refuses the binding if one of them does not allow it.
        for governance in governing {
            if !updated.governing_data_sources.contains(governance) {
                updated.governing_data_sources.push(governance.clone());
            }
        }
        match self
            .registry(crate::session_write::RegistryOp::RecordAccountAffinity {
                session_id: record.id.clone(),
                affinity: updated,
            })
            .await
        {
            Some(crate::run_sessions::RegistryAnswer::Failed(why)) if self.hub.is_some() => {
                Err(anyhow::Error::new(BindingUncheckedOnHub(why)))
                    .context("recording the session's account binding")
            }
            Some(answer) => match answer.error() {
                Some(error) => Err(error).context("recording the session's account binding"),
                None => Ok(()),
            },
            None => Ok(()),
        }
    }

    /// Record the workspace facts of this launch (`facts`: the repositories
    /// the workspace includes and whether the session's view is a subset of
    /// it, [`crate::agent::repo_llm_policy::launch_workspace_facts`]) on the
    /// session's exposure record, beside the exposure set
    /// (`specs/Credentials-Management.md`, "History exposure, in general" and
    /// "What the record holds, and how it grows"). Every launch of a known
    /// session records them, whatever account it runs on (ambient
    /// credentials, the remote proxy's) and whether or not a policy restricts
    /// the workspace; a continuation's launch records its own. They decide
    /// nothing about which account the launch may use, so a failure to record
    /// them is logged, never a launch failure.
    pub async fn record_workspace_facts(
        &self,
        record: &SessionRecord,
        facts: &ah_domain_types::WorkspaceFacts,
    ) {
        use crate::run_sessions::RegistryAnswer;
        let answer = self
            .registry(crate::session_write::RegistryOp::RecordWorkspaceFacts {
                session_id: record.id.clone(),
                facts: facts.clone(),
            })
            .await;
        match answer {
            None => {}
            Some(RegistryAnswer::Value(serde_json::Value::Bool(false))) => warn!(
                session_id = %record.id,
                "The session has no row to record the launch's workspace facts on"
            ),
            Some(RegistryAnswer::Value(_)) => {
                debug!(session_id = %record.id, ?facts, "Recorded the launch's workspace facts")
            }
            Some(RegistryAnswer::Queued) => debug!(
                session_id = %record.id,
                "The launch's workspace facts wait for the daemon"
            ),
            Some(answer) => warn!(
                session_id = %record.id,
                "Could not record the launch's workspace facts: {answer:?}"
            ),
        }
    }

    /// Record the launch's account notice (FC10, rule 5: which accounts it
    /// considered and which it picked) on the session's durable event log, as
    /// a log event (`warn` when it starts on an account at its limit, `info`
    /// otherwise) whose message begins `account_selection:`
    /// ([`AccountNotice::log_message`](crate::agent::account_resolution::AccountNotice::log_message)):
    /// `ah session show`, the hub and the monitor read the log. A failure to record is logged, never a launch failure.
    pub async fn record_account_notice(
        &self,
        record: &SessionRecord,
        notice: &crate::agent::account_resolution::AccountNotice,
    ) {
        if !self.has_registry() {
            return;
        }
        let event =
            ah_rest_api_contract::SessionEvent::Log(ah_rest_api_contract::types::SessionLogEvent {
                // A warning when the session starts on an account at its
                // limit; otherwise the choice is information.
                level: if notice.limited_until.is_some() {
                    ah_rest_api_contract::types::SessionLogLevel::Warn
                } else {
                    ah_rest_api_contract::types::SessionLogLevel::Info
                },
                message: notice.log_message().into_bytes(),
                tool_execution_id: None,
                timestamp: now_ms(),
            });
        let payload = match serde_json::to_string(&event) {
            Ok(payload) => payload,
            Err(error) => {
                warn!(session_id = %record.id, "Could not encode the account notice: {error}");
                return;
            }
        };
        if let Some(error) = self
            .registry(crate::session_write::RegistryOp::RecordAccountNotice {
                session_id: record.id.clone(),
                payload,
            })
            .await
            .and_then(|answer| answer.error())
        {
            warn!(session_id = %record.id, "Could not record the account notice: {error:#}");
        }
    }

    /// Record the remote LLM proxy host's account `account` of `agent` as
    /// the session's associated account when the session has none yet
    /// (`RAR-AREQ6`; `specs/Remote-LLM-Proxy-Account-Selection.md`
    /// § Affinity). A later proxy-side switch is not mirrored here; the
    /// proxy's own affinity record follows it. SDS7: the directories granted
    /// at launch (`governing`) join the governing set with the binding, as
    /// in [`Self::record_launch`], so the store refuses a proxy-host account
    /// one of them does not allow.
    pub async fn record_remote_launch(
        &self,
        record: &SessionRecord,
        account: &str,
        agent: AgentSoftware,
        governing: &[ah_domain_types::DataSourceGovernance],
    ) -> Result<()> {
        let account = Account::new(account.to_string(), agent);
        self.record_launch(record, &account, None, governing).await
    }

    /// Complete `Resuming` → `Live` for a continuation this launch resumed.
    pub async fn mark_live(&self, session_id: &str) {
        match self
            .read::<bool>(crate::session_write::RegistryOp::MarkResumedLive {
                session_id: session_id.to_string(),
            })
            .await
        {
            Ok(None) => {}
            Ok(Some(true)) => info!(session_id, "Resumed session is Live"),
            Ok(Some(false)) => debug!(session_id, "Session was not Resuming; status left as is"),
            Err(error) => warn!(
                session_id,
                "Could not mark the resumed session Live: {error}"
            ),
        }
    }
}

/// Whether `record`'s session is still `Live` on its account: its row is
/// `running`, so its agent holds a slot on the account and a launch under its
/// id (a `switch-os` target taking over a live session) binds no new session.
/// Every other status is not: a `Dormant` session (`paused`, `stopped`,
/// `interrupted` after a crash) holds no slot, and one `Session::deliver`
/// has just reserved as `Resuming` (or one being provisioned) starts a new
/// agent, so its affinity is a preference bounded like any other
/// (`specs/Credentials-Management.md` § Five-hour admission, "Every binding
/// path").
pub fn session_is_live(record: &SessionRecord) -> bool {
    matches!(
        ah_rest_api_contract::SessionStatus::from_wire_str(&record.status),
        Some(ah_rest_api_contract::SessionStatus::Running)
    )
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

/// SDS7: refuse a launch whose LLM account a data source granted at launch
/// does not allow, or that runs on ambient credentials (`account` is `None`)
/// while such a source restricts accounts or providers: neither can be shown
/// to satisfy the source (`disjoint-data-source-policy`).
///
/// # Errors
///
/// Naming the source and the account.
pub fn refuse_account_outside_governance(
    governing: &[ah_domain_types::DataSourceGovernance],
    account: Option<&Account>,
) -> Result<()> {
    for governance in governing {
        let permitted = match account {
            Some(account) => {
                governance.permits(Some(&account.name), provider_of(account).as_deref())
            }
            None => !governance.restricts(),
        };
        if !permitted {
            anyhow::bail!(
                "{}: the session is granted {}, which does not allow {}; choose an account it \
                 allows with --account",
                ah_domain_types::DISJOINT_DATA_SOURCE_POLICY_CODE,
                governance.source,
                account.map_or_else(
                    || "a launch on ambient credentials".to_string(),
                    |account| format!("the LLM account {}", account.name)
                ),
            );
        }
    }
    Ok(())
}

/// Whether a session's persisted policy restricts anything (so ambient,
/// unregistered credentials cannot stand in for a permitted account).
pub fn persisted_restricts(persisted: Option<&SessionAccountAffinity>) -> bool {
    persisted.is_some_and(|affinity| {
        affinity.effective_allowed_accounts.is_some()
            || affinity.effective_allowed_providers.is_some()
            // SDS7: a data source in the governing set that restricts
            // accounts or providers restricts the session as well.
            || affinity.governing_data_sources.iter().any(|source| source.restricts())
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
    use ah_local_db::{SessionStore, TenantContext};

    /// SDS7 on the remote LLM proxy launch path: the proxy host's account is
    /// recorded through `record_remote_launch`, and the directories granted
    /// at launch go with it. (a) A directory that allows the proxy host's
    /// account joins the session's governing set together with the binding.
    /// (b) A directory that excludes it makes the store refuse the binding,
    /// leaving the row unbound with an empty governing set, and the launch
    /// itself is refused (`refuse_account_outside_governance`, which runs
    /// next on that path, where the credentials are the proxy's and not a
    /// local account).
    ///
    /// No mocks: a real SQLite daemon database opened through
    /// `LaunchAccountAffinity::open`, the production store and its gate.
    /// Accounts, directories and session ids are invented.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_proxy_host_binding_carries_the_launch_directory_grants() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let db = Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .expect("create the daemon database");
        let store = SessionStore::for_database(&db, &TenantContext::default());
        for id in ["sds7-remote-allowed", "sds7-remote-excluded"] {
            store
                .insert(&SessionRecord::new(id, "running", "2026-10-23T08:00:00Z"))
                .await
                .expect("insert the session row");
        }
        let directory = |accounts: &[&str]| ah_domain_types::DataSourceGovernance {
            source: "directory:fixture-notes".to_string(),
            allowed_providers: None,
            allowed_accounts: Some(accounts.iter().map(|a| a.to_string()).collect()),
        };

        // (a) The directory allows the proxy host's account.
        let allowing = vec![directory(&["claude:fixture-proxy-account"])];
        let launch = LaunchAccountAffinity::open(Some(&path), Some("sds7-remote-allowed")).await;
        let record = launch.record().await.expect("the row");
        launch
            .record_remote_launch(
                &record,
                "fixture-proxy-account",
                AgentSoftware::Claude,
                &allowing,
            )
            .await
            .expect("the binding is recorded");
        let row = store.get("sds7-remote-allowed").await.unwrap().expect("row");
        assert_eq!(
            row.associated_account.as_deref(),
            Some("fixture-proxy-account")
        );
        assert_eq!(
            row.governing_data_sources, allowing,
            "the granted directory joins the governing set with the binding"
        );

        // (b) The directory excludes the proxy host's account.
        let excluding = vec![directory(&["claude:fixture-home-account"])];
        let launch = LaunchAccountAffinity::open(Some(&path), Some("sds7-remote-excluded")).await;
        let record = launch.record().await.expect("the row");
        let refused = launch
            .record_remote_launch(
                &record,
                "fixture-proxy-account",
                AgentSoftware::Claude,
                &excluding,
            )
            .await
            .expect_err("the store refuses the binding");
        assert!(
            refused.chain().any(|cause| matches!(
                cause.downcast_ref::<ah_local_db::Error>(),
                Some(ah_local_db::Error::DataSourcePolicy(_))
            )),
            "{refused:#}"
        );
        let row = store.get("sds7-remote-excluded").await.unwrap().expect("row");
        assert_eq!(row.associated_account, None, "no binding is left behind");
        assert!(row.governing_data_sources.is_empty());
        // The launch on the proxy host's credentials is refused as well.
        let launch_refusal =
            refuse_account_outside_governance(&excluding, None).expect_err("the launch is refused");
        assert!(
            launch_refusal.to_string().contains("disjoint-data-source-policy"),
            "{launch_refusal}"
        );
    }

    /// FC10, requirement 3: a session's affinity does not keep it on an
    /// account known to be at a limit while another account is free. The
    /// continuation of a session bound to an account whose weekly limit is
    /// reached (reset days ahead) re-binds to an account with no data, with
    /// the switch recorded on the row; with every account at its limit it
    /// keeps its own account rather than failing.
    ///
    /// No mocks: a real SQLite daemon database, the production store and
    /// `resume_session_account_affinity`; invented accounts in a temporary
    /// registry, and the limit reading seeded in memory.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_continuation_leaves_an_account_at_its_limit_for_a_free_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            ah_home_override: Some(dir.path().join("ah-home")),
            ..CredentialsConfig::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.ok();
        for name in ["fc10-exhausted", "fc10-no-data"] {
            let account = Account::new(name.to_string(), AgentSoftware::Claude);
            registry.add_account(account.clone()).await.expect("add the account");
            store_claude_login(&config, &account, true).await;
        }
        registry.save().await.expect("save the registry");

        let path = dir.path().join("daemon.sqlite");
        let db = Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .expect("create the daemon database");
        let store = SessionStore::for_database(&db, &TenantContext::default());
        let bound = launch_affinity(
            SessionAccountAffinity::default(),
            &Account::new("fc10-exhausted".to_string(), AgentSoftware::Claude),
            Some("anthropic".to_string()),
            None,
            10,
        );
        for id in ["fc10-one-free", "fc10-none-free"] {
            store
                .insert(&SessionRecord::new(id, "running", "2026-10-28T08:00:00Z"))
                .await
                .expect("insert the session row");
            store.record_account_affinity(id, &bound).await.expect("bind the session");
        }

        let at_limit = |reset_in: chrono::Duration| ah_credentials::RateLimitInfo {
            usage_percent: Some(100),
            reset_at: Some(chrono::Utc::now() + reset_in),
            window_seconds: Some(604_800),
            observed_at: chrono::Utc::now() - chrono::Duration::minutes(12),
            ..ah_credentials::RateLimitInfo::default()
        };
        let weekly = ah_credentials::account_limits::WindowKind::Weekly;
        let one_held = ah_credentials::InMemoryLimitSnapshots::new().with_window(
            AgentSoftware::Claude,
            "fc10-exhausted",
            weekly,
            at_limit(chrono::Duration::days(2) + chrono::Duration::hours(22)),
        );

        let launch = LaunchAccountAffinity::open(Some(&path), Some("fc10-one-free")).await;
        let record = launch.record().await.expect("the row");
        let binding = launch
            .rebind_continuation(
                &record,
                &config,
                &AgentSoftware::Claude,
                &LiveSessionCounts::new(),
                &one_held,
            )
            .await
            .expect("the continuation re-binds")
            .expect("a binding");
        assert_eq!(binding.account, "fc10-no-data");
        assert_eq!(binding.switched_from.as_deref(), Some("fc10-exhausted"));
        let row = store.get("fc10-one-free").await.unwrap().expect("row");
        assert_eq!(row.associated_account.as_deref(), Some("fc10-no-data"));

        // Both accounts at a limit: no account is free, so the session keeps
        // the one it is bound to.
        let both_held = one_held.with_window(
            AgentSoftware::Claude,
            "fc10-no-data",
            weekly,
            at_limit(chrono::Duration::days(1)),
        );
        let launch = LaunchAccountAffinity::open(Some(&path), Some("fc10-none-free")).await;
        let record = launch.record().await.expect("the row");
        let binding = launch
            .rebind_continuation(
                &record,
                &config,
                &AgentSoftware::Claude,
                &LiveSessionCounts::new(),
                &both_held,
            )
            .await
            .expect("the continuation re-binds")
            .expect("a binding");
        assert_eq!(binding.account, "fc10-exhausted");
        assert_eq!(binding.switched_from, None);
    }

    /// Store an invented Claude login for `account`: valid for hours, or
    /// signed out (its refresh token expired on 2026-10-14).
    async fn store_claude_login(config: &CredentialsConfig, account: &Account, valid: bool) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let expired_ms = 1_791_936_000_000_i64;
        let oauth = if valid {
            serde_json::json!({
                "accessToken": format!("invented-{}", account.name),
                "refreshToken": format!("invented-{}-refresh", account.name),
                "expiresAt": now_ms + 6 * 3_600_000,
                "subscriptionType": "max"
            })
        } else {
            serde_json::json!({
                "accessToken": format!("invented-{}", account.name),
                "refreshToken": format!("invented-{}-refresh", account.name),
                "expiresAt": expired_ms - 3_600_000,
                "refreshTokenExpiresAt": expired_ms,
                "subscriptionType": "max"
            })
        };
        ah_credentials::storage::write_account_credentials(
            config,
            account,
            &serde_json::json!({ "claudeAiOauth": oauth }),
            None,
            None,
        )
        .await
        .expect("store the invented login");
    }

    /// FC10, rule 6: a continuation bound to an account at its limit does not
    /// fall back to an account this host cannot launch (a signed-out login,
    /// an account whose credential is not stored here), and such an account
    /// does not count as free: with no launchable account free, the session
    /// keeps its own.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_continuation_never_falls_back_to_a_signed_out_or_absent_account() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = CredentialsConfig {
            ah_home_override: Some(dir.path().join("ah-home")),
            ..CredentialsConfig::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.ok();
        for (name, stored) in [
            ("fc10-exhausted", Some(true)),
            ("fc10-signed-out", Some(false)),
            ("fc10-elsewhere", None),
        ] {
            let account = Account::new(name.to_string(), AgentSoftware::Claude);
            registry.add_account(account.clone()).await.expect("add the account");
            if let Some(valid) = stored {
                store_claude_login(&config, &account, valid).await;
            }
        }
        registry.save().await.expect("save the registry");

        let path = dir.path().join("daemon.sqlite");
        let db = Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .expect("create the daemon database");
        let store = SessionStore::for_database(&db, &TenantContext::default());
        let bound = launch_affinity(
            SessionAccountAffinity::default(),
            &Account::new("fc10-exhausted".to_string(), AgentSoftware::Claude),
            Some("anthropic".to_string()),
            None,
            10,
        );
        store
            .insert(&SessionRecord::new(
                "fc10-unlaunchable-free",
                "running",
                "2026-11-04T08:00:00Z",
            ))
            .await
            .expect("insert the session row");
        store
            .record_account_affinity("fc10-unlaunchable-free", &bound)
            .await
            .expect("bind the session");
        let held = ah_credentials::InMemoryLimitSnapshots::new().with_window(
            AgentSoftware::Claude,
            "fc10-exhausted",
            ah_credentials::account_limits::WindowKind::Weekly,
            ah_credentials::RateLimitInfo {
                usage_percent: Some(100),
                reset_at: Some(chrono::Utc::now() + chrono::Duration::hours(3)),
                observed_at: chrono::Utc::now() - chrono::Duration::minutes(5),
                ..ah_credentials::RateLimitInfo::default()
            },
        );

        let launch = LaunchAccountAffinity::open(Some(&path), Some("fc10-unlaunchable-free")).await;
        let record = launch.record().await.expect("the row");
        let binding = launch
            .rebind_continuation(
                &record,
                &config,
                &AgentSoftware::Claude,
                &LiveSessionCounts::new(),
                &held,
            )
            .await
            .expect("the continuation re-binds")
            .expect("a binding");
        assert_eq!(binding.account, "fc10-exhausted");
        assert_eq!(binding.switched_from, None);
    }

    #[test]
    #[serial_test::parallel(env)]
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

    /// FM2 Spec Changes record 20 ("What the pin is, and when it may
    /// break"): when a rotation breaks the pin of a seeded session, its
    /// exposure set decides which accounts may take it over. The seed
    /// inherits the parent's handoff ([`crate::session_seed::seed_affinity`]):
    /// repositories whose policy permits `corp-a` and `corp-b`, and a data
    /// source that permits `corp-a` only. The launch's rotation alternates
    /// (`persisted_permits`, which `proxy_alternate_credentials` applies) and
    /// the proxy's switch decision (`SessionAccountBinding::permits`, given
    /// the persisted allow-list and governing set) both refuse `corp-b`
    /// (outside the data source) and `personal` (outside the repositories),
    /// and admit `corp-a`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_seeded_sessions_exposure_decides_who_may_take_it_over() {
        let mut parent = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
            history_exposed_repositories: vec!["api".to_string()],
            governing_data_sources: vec![ah_domain_types::DataSourceGovernance {
                source: "directory:finance".to_string(),
                allowed_providers: None,
                allowed_accounts: Some(vec!["corp-a".to_string()]),
            }],
            ..SessionAccountAffinity::default()
        };
        parent.bind(
            "corp-a",
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1,
        );
        let seeded = crate::session_seed::seed_affinity(&parent, 2);
        let account = |name: &str| Account::new(name.to_string(), AgentSoftware::Claude);
        assert!(persisted_permits(Some(&seeded), &account("corp-a")));
        assert!(
            !persisted_permits(Some(&seeded), &account("corp-b")),
            "the data source in the exposure set excludes it"
        );
        assert!(
            !persisted_permits(Some(&seeded), &account("personal")),
            "the exposed repositories exclude it"
        );
        let binding = llm_api_proxy::rate_limit_wait::SessionAccountBinding {
            associated_account: seeded.associated_account.clone(),
            provider: seeded.associated_provider.clone(),
            permitted_accounts: seeded.effective_allowed_accounts.clone(),
            governing_data_sources: seeded.governing_data_sources.clone(),
            ..Default::default()
        };
        assert!(binding.permits("corp-a"));
        assert!(!binding.permits("corp-b"));
        assert!(!binding.permits("personal"));
    }

    /// SDS7: a directory granted at launch narrows which accounts the launch
    /// may run on (the persisted policy the account resolution honours), and a
    /// launch outside it, or on ambient credentials, is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_granted_directory_confines_the_launch_account() {
        let allowed = Account::new("home-acct".to_string(), AgentSoftware::Claude);
        let other = Account::new("work-acct".to_string(), AgentSoftware::Claude);
        let governing = vec![ah_domain_types::DataSourceGovernance {
            source: "directory:finance".to_string(),
            allowed_providers: None,
            allowed_accounts: Some(vec!["claude:home-acct".to_string()]),
        }];
        let persisted = SessionAccountAffinity {
            governing_data_sources: governing.clone(),
            ..Default::default()
        };
        assert!(persisted_permits(Some(&persisted), &allowed));
        assert!(!persisted_permits(Some(&persisted), &other));
        assert!(
            persisted_restricts(Some(&persisted)),
            "ambient credentials are refused"
        );
        refuse_account_outside_governance(&governing, Some(&allowed)).expect("allowed");
        let refused = refuse_account_outside_governance(&governing, Some(&other))
            .expect_err("outside the directory's accounts");
        assert!(
            refused.to_string().contains("disjoint-data-source-policy"),
            "{refused}"
        );
        assert!(refuse_account_outside_governance(&governing, None).is_err());
        // Negative control: an unrestricted directory admits ambient credentials.
        let open = vec![ah_domain_types::DataSourceGovernance::unrestricted(
            "directory:notes",
        )];
        refuse_account_outside_governance(&open, None).expect("unrestricted");
        assert!(!persisted_restricts(Some(&SessionAccountAffinity {
            governing_data_sources: open,
            ..Default::default()
        })));
    }

    // =========================================================================
    // SEL-T-136 at a local continuation's re-binding (EWS9 S2c): a `Dormant`
    // session being resumed holds no slot and starts a new agent on its
    // account, so its persisted account is a preference (rule 2 of
    // § Accounts known to be at a limit, `MAS-INV5`): it is kept only below
    // its concurrency bound and when the admission stage does not refuse it,
    // and the fallback chooses through that stage (§ Five-hour admission,
    // "Every binding path"). The launcher's cap is the configured
    // `max-concurrent-per-account`, 2 when unset as here, and an account
    // with no reading is held to the smaller of it and 2.
    //
    // No mocks: a real SQLite daemon database, the production store and
    // `resume_session_account_affinity`, a temporary registry with invented
    // signed-in accounts, and the limit readings seeded in memory.
    // =========================================================================

    /// A temporary AH home whose registry holds the signed-in Claude accounts
    /// `names`, and a daemon database with one row per `(id, status)` of
    /// `sessions`, each bound to `persisted`.
    async fn continuation_fixture(
        dir: &Path,
        names: &[&str],
        persisted: &str,
        sessions: &[(&str, &str)],
    ) -> (CredentialsConfig, PathBuf) {
        let config = CredentialsConfig {
            ah_home_override: Some(dir.join("ah-home")),
            ..CredentialsConfig::default()
        };
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.ok();
        for name in names {
            let account = Account::new((*name).to_string(), AgentSoftware::Claude);
            registry.add_account(account.clone()).await.expect("add the account");
            store_claude_login(&config, &account, true).await;
        }
        registry.save().await.expect("save the registry");

        let path = dir.join("daemon.sqlite");
        let db = Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
            .await
            .expect("create the daemon database");
        let store = SessionStore::for_database(&db, &TenantContext::default());
        let bound = launch_affinity(
            SessionAccountAffinity::default(),
            &Account::new(persisted.to_string(), AgentSoftware::Claude),
            Some("anthropic".to_string()),
            None,
            10,
        );
        for (id, status) in sessions {
            store
                .insert(&SessionRecord::new(*id, *status, "2026-11-23T08:00:00Z"))
                .await
                .expect("insert the session row");
            store.record_account_affinity(id, &bound).await.expect("bind the session");
        }
        (config, path)
    }

    /// The continuation of session `id` under `live` sessions per account and
    /// `limits`, with what it logged at WARN.
    async fn rebind_logged(
        path: &Path,
        id: &str,
        config: &CredentialsConfig,
        live: &[(&str, u32)],
        limits: &dyn LimitSnapshotSource,
    ) -> (ResumedAccountBinding, String) {
        let live: LiveSessionCounts =
            live.iter().map(|(name, count)| ((*name).to_string(), *count)).collect();
        let launch = LaunchAccountAffinity::open(Some(path), Some(id)).await;
        let record = launch.record().await.expect("the row");
        let (binding, logged) = crate::agent::credential_selection::warnings_while(
            launch.rebind_continuation(&record, config, &AgentSoftware::Claude, &live, limits),
        )
        .await;
        let binding = binding.expect("the continuation re-binds").expect("a persisted binding");
        (binding, logged)
    }

    /// `name`'s 5-hour window as the gate refuses it with one live session:
    /// 95 % of its 1 000 requests spent and 4 hours left, its week 10 % used.
    fn refused_by_the_gate(
        snapshots: ah_credentials::InMemoryLimitSnapshots,
        name: &str,
    ) -> ah_credentials::InMemoryLimitSnapshots {
        let now = chrono::Utc::now();
        snapshots
            .with_window(
                AgentSoftware::Claude,
                name,
                ah_credentials::account_limits::WindowKind::Rolling5h,
                ah_credentials::RateLimitInfo {
                    requests_limit: Some(1_000),
                    requests_remaining: Some(50),
                    reset_at: Some(now + chrono::Duration::hours(4)),
                    window_seconds: Some(5 * 3_600),
                    observed_at: now,
                    ..ah_credentials::RateLimitInfo::default()
                },
            )
            .with_window(
                AgentSoftware::Claude,
                name,
                ah_credentials::account_limits::WindowKind::Weekly,
                ah_credentials::RateLimitInfo {
                    usage_percent: Some(10),
                    reset_at: Some(now + chrono::Duration::days(5)),
                    window_seconds: Some(604_800),
                    observed_at: now,
                    ..ah_credentials::RateLimitInfo::default()
                },
            )
    }

    /// The first line of `logged` that names `admission` (a selection
    /// reason) and `account=<account>` at WARN.
    fn assert_logged_override(logged: &str, admission: &str, account: &str) {
        let line = logged
            .lines()
            .find(|line| line.contains(admission))
            .unwrap_or_else(|| panic!("no logged {admission}: {logged:?}"));
        assert!(
            line.contains("WARN") && line.contains(&format!("account={account}")),
            "{line}"
        );
    }

    /// A resumed `Dormant` session whose persisted account is at its
    /// concurrency bound re-binds to an account with room and records the
    /// switch; the same account at the same load stays with a session still
    /// `Live` on it (no new binding, outside the bound, `MAS-INV5`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resumed_dormant_session_leaves_its_account_at_its_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (config, path) = continuation_fixture(
            dir.path(),
            &["persisted", "spare"],
            "persisted",
            &[("dormant-at-cap", "paused"), ("live-at-cap", "running")],
        )
        .await;
        let none = ah_credentials::InMemoryLimitSnapshots::new();
        let at_cap = [("persisted", 2)];

        let (binding, _) = rebind_logged(&path, "dormant-at-cap", &config, &at_cap, &none).await;
        assert_eq!(
            binding.account, "spare",
            "a Dormant session is a new binding"
        );
        assert_eq!(binding.switched_from.as_deref(), Some("persisted"));

        let (binding, _) = rebind_logged(&path, "live-at-cap", &config, &at_cap, &none).await;
        assert_eq!(
            binding.account, "persisted",
            "a Live session keeps its account"
        );
        assert_eq!(binding.switched_from, None);
    }

    /// A resumed `Dormant` session whose persisted account the admission
    /// stage refuses (below its bound) re-binds to an account it admits and
    /// records the switch.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resumed_dormant_session_leaves_its_account_refused_by_the_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (config, path) = continuation_fixture(
            dir.path(),
            &["persisted", "spare"],
            "persisted",
            &[("dormant-refused", "paused")],
        )
        .await;
        let refused =
            refused_by_the_gate(ah_credentials::InMemoryLimitSnapshots::new(), "persisted");

        let (binding, _) = rebind_logged(
            &path,
            "dormant-refused",
            &config,
            &[("persisted", 1)],
            &refused,
        )
        .await;
        assert_eq!(binding.account, "spare");
        assert_eq!(binding.switched_from.as_deref(), Some("persisted"));
    }

    /// A resumed `Dormant` session whose persisted account has room (below
    /// its bound, no refusal) keeps it, though another account carries less
    /// load: the affinity is honoured as a preference, the warm prompt cache
    /// kept.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resumed_dormant_session_keeps_its_account_with_room() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (config, path) = continuation_fixture(
            dir.path(),
            &["persisted", "spare"],
            "persisted",
            &[("dormant-with-room", "paused")],
        )
        .await;
        let none = ah_credentials::InMemoryLimitSnapshots::new();

        let (binding, logged) = rebind_logged(
            &path,
            "dormant-with-room",
            &config,
            &[("persisted", 1)],
            &none,
        )
        .await;
        assert_eq!(binding.account, "persisted");
        assert_eq!(binding.switched_from, None);
        assert!(!logged.contains("override"), "{logged}");
    }

    /// The continuation's fallback runs the admission stage and keeps the
    /// cap: (a) a persisted account held at its weekly limit whose one
    /// alternate the gate refuses reaches that alternate only through the
    /// logged `five_hour_override` (an interactive launch is never refused);
    /// (b) a lone persisted account at its bound, with no alternate, is kept
    /// only through the logged `cap_override`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_continuation_fallback_keeps_the_cap_and_the_gate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (config, path) = continuation_fixture(
            dir.path(),
            &["persisted", "refused"],
            "persisted",
            &[("held-refused-alternate", "paused")],
        )
        .await;
        let now = chrono::Utc::now();
        let limits = refused_by_the_gate(ah_credentials::InMemoryLimitSnapshots::new(), "refused")
            .with_window(
                AgentSoftware::Claude,
                "persisted",
                ah_credentials::account_limits::WindowKind::Weekly,
                ah_credentials::RateLimitInfo {
                    usage_percent: Some(100),
                    reset_at: Some(now + chrono::Duration::days(2)),
                    window_seconds: Some(604_800),
                    observed_at: now - chrono::Duration::minutes(5),
                    ..ah_credentials::RateLimitInfo::default()
                },
            );
        let (binding, logged) = rebind_logged(
            &path,
            "held-refused-alternate",
            &config,
            &[("refused", 1)],
            &limits,
        )
        .await;
        assert_eq!(binding.account, "refused");
        assert_eq!(binding.switched_from.as_deref(), Some("persisted"));
        assert_logged_override(&logged, "five_hour_override", "refused");

        let dir = tempfile::tempdir().expect("tempdir");
        let (config, path) =
            continuation_fixture(dir.path(), &["lone"], "lone", &[("lone-at-cap", "paused")]).await;
        let none = ah_credentials::InMemoryLimitSnapshots::new();
        let (binding, logged) =
            rebind_logged(&path, "lone-at-cap", &config, &[("lone", 2)], &none).await;
        assert_eq!(binding.account, "lone");
        assert_eq!(binding.switched_from, None);
        assert_logged_override(&logged, "cap_override", "lone");
    }

    /// A PostgreSQL hub with `session_id` recorded as `status`, its daemon's
    /// session writer in this process (the route a launch reaches it by), and
    /// the hub's queue-location marker beside a `daemon.sqlite` path that
    /// nothing may create.
    async fn postgres_hub(
        session_id: &str,
        status: &str,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        Database,
        crate::session_write::SessionWriteRoute,
    ) {
        let url = crate::daemon::queue_writer::test_support::postgres_hub_with_session(
            session_id, status,
        )
        .await;
        let hub = Database::open_single_owner_postgres(&url, &ah_local_db::PoolConfig::default())
            .await
            .expect("the hub's database");
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&daemon_db, "hub-test")
            .expect("the hub's marker");
        let writer =
            crate::daemon::session_writer::DaemonSessionWriter::for_hub(&daemon_db, hub.clone());
        let route = crate::session_write::SessionWriteRoute::in_process(&daemon_db, writer);
        (dir, daemon_db, hub, route)
    }

    /// The hub's daemon as the processes below `ah-cli` reach it
    /// (`ah_server::session_registry_reader`), in this process: each read is
    /// performed on this test's runtime, which owns the hub's pool.
    #[derive(Debug)]
    struct InProcessRegistry {
        writer: std::sync::Arc<crate::daemon::session_writer::DaemonSessionWriter>,
        database: PathBuf,
        runtime: tokio::runtime::Handle,
    }

    #[async_trait::async_trait]
    impl ah_server::session_registry_reader::RegistryReader for InProcessRegistry {
        async fn read(
            &self,
            op: &crate::session_write::RegistryOp,
        ) -> std::result::Result<serde_json::Value, String> {
            let payload = ah_core::session_registry_wire::registry_request_payload(
                &self.database,
                "registry-read",
                op,
            )
            .map_err(|error| error.to_string())?;
            let writer = std::sync::Arc::clone(&self.writer);
            let reply = self
                .runtime
                .spawn(async move { writer.perform_registry(&payload).await })
                .await
                .map_err(|error| error.to_string())?;
            ah_core::session_registry_wire::registry_reply_value(
                serde_json::to_value(reply).map_err(|error| error.to_string())?,
            )
        }
    }

    /// R2: on a PostgreSQL hub the recorder's account handoff reads the
    /// session's affinity from the hub's database through the daemon, and
    /// numbers it into the stream; `daemon.sqlite` is never opened or
    /// created.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn the_recorders_account_handoff_on_a_postgres_hub_reads_through_the_daemon() {
        let id = "ses-r2-handoff";
        let (_dir, daemon_db, hub, _route) = postgres_hub(id, "running").await;
        let store = SessionStore::for_database(&hub, &TenantContext::default());
        let bound = launch_affinity(
            SessionAccountAffinity::default(),
            &Account::new("hub-account".to_string(), AgentSoftware::Claude),
            Some("anthropic".to_string()),
            None,
            10,
        );
        store.record_account_affinity(id, &bound).await.expect("bind the hub's row");
        let writer =
            crate::daemon::session_writer::DaemonSessionWriter::for_hub(&daemon_db, hub.clone());
        let registry = std::sync::Arc::new(InProcessRegistry {
            writer,
            database: daemon_db.clone(),
            runtime: tokio::runtime::Handle::current(),
        });
        assert!(
            ah_server::session_registry_reader::registry_is_the_daemons(&daemon_db),
            "the hub's marker makes the registry the daemon's"
        );
        let mut producer =
            ah_server::producer_account_handoff::ProducerAccountHandoff::with_registry(
                id,
                Some(daemon_db.clone()),
                ah_server::session_registry_reader::registry_is_the_daemons(&daemon_db).then_some(
                    registry
                        as std::sync::Arc<dyn ah_server::session_registry_reader::RegistryReader>,
                ),
            );
        let input = ah_rest_api_contract::SessionEvent::UserInput(
            ah_rest_api_contract::SessionUserInputEvent {
                content: b"go".to_vec(),
                input_type: b"text".to_vec(),
                user_id: None,
                user_name: None,
                timestamp: 2,
            },
        );
        let pending = producer.refresh(&input).await;
        assert!(
            pending.is_some(),
            "the hub's affinity is numbered into the stream"
        );
        assert!(
            !daemon_db.exists(),
            "the recorder opened daemon.sqlite on a hub"
        );
    }

    /// On a PostgreSQL hub a launch reads its session's row and the live
    /// per-account counts from the hub's database through the daemon, and
    /// records its binding and workspace facts there. `daemon.sqlite`, which
    /// holds no registry on a hub, is never created (`specs/Auto-Daemonization.md`
    /// § "Work that runs once per host", R1 of the registry's other readers).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_launch_on_a_postgres_hub_reads_and_binds_through_the_daemon() {
        let id = "ses-r1-bind";
        let (_dir, daemon_db, hub, route) = postgres_hub(id, "running").await;
        let launch = LaunchAccountAffinity::on_hub_through(&daemon_db, Some(id), route);
        let record = launch.record().await.expect("the hub's row, through the daemon");
        assert_eq!(record.id, id);
        let account = Account::new("hub-account".to_string(), AgentSoftware::Claude);
        launch.record_launch(&record, &account, None, &[]).await.expect("the binding");
        let facts = ah_domain_types::WorkspaceFacts::default();
        launch.record_workspace_facts(&record, &facts).await;

        let store = SessionStore::for_database(&hub, &TenantContext::default());
        let bound = store.account_affinity(id).await.expect("read").expect("the row");
        assert_eq!(bound.associated_account.as_deref(), Some("hub-account"));
        let counts = launch.live_session_counts(None).await;
        assert_eq!(counts.get("hub-account"), Some(&1), "{counts:?}");
        assert!(
            !daemon_db.exists(),
            "the launch created daemon.sqlite on a hub"
        );
    }

    /// A resumed (dormant) session on a PostgreSQL hub keeps its persisted
    /// account: the re-bind runs as one transaction on the hub's database
    /// through the daemon, moving the row to resuming there, and completing
    /// the launch moves it to live.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resumed_session_on_a_postgres_hub_is_rebound_in_postgres() {
        let id = "ses-r1-resume";
        let dir = tempfile::tempdir().expect("tempdir");
        // The credentials of the fixture; its own SQLite registry is unused.
        let (config, _unused) =
            continuation_fixture(dir.path(), &["persisted", "spare"], "persisted", &[]).await;
        let (_state, daemon_db, hub, route) = postgres_hub(id, "paused").await;
        let store = SessionStore::for_database(&hub, &TenantContext::default());
        let bound = launch_affinity(
            SessionAccountAffinity::default(),
            &Account::new("persisted".to_string(), AgentSoftware::Claude),
            Some("anthropic".to_string()),
            None,
            10,
        );
        store.record_account_affinity(id, &bound).await.expect("bind the hub's row");

        let launch = LaunchAccountAffinity::on_hub_through(&daemon_db, Some(id), route);
        let record = launch.record().await.expect("the hub's row");
        let none = ah_credentials::InMemoryLimitSnapshots::new();
        let live: LiveSessionCounts = [("persisted".to_string(), 1)].into_iter().collect();
        let binding = launch
            .rebind_continuation(&record, &config, &AgentSoftware::Claude, &live, &none)
            .await
            .expect("the re-bind")
            .expect("a persisted binding");
        assert_eq!(binding.account, "persisted");
        let status = |row: Option<SessionRecord>| row.expect("the row").status;
        assert_eq!(status(store.get(id).await.expect("read")), "resuming");
        launch.mark_live(id).await;
        assert_eq!(status(store.get(id).await.expect("read")), "running");
        assert!(
            !daemon_db.exists(),
            "the launch created daemon.sqlite on a hub"
        );
    }

    /// On a hub with no daemon answering, the reads and the two state changes
    /// fail at once and are never performed later, while a blind record
    /// queues and is performed once the daemon answers again. The re-bind is
    /// the case that matters: replayed later, it could re-bind a session
    /// another launch had resumed meanwhile.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn with_no_daemon_on_a_hub_only_the_blind_records_queue() {
        use crate::session_write::{SessionOp, SessionWriteReply, StubRoute, Unavailable};
        use std::sync::{Arc, Mutex, atomic::AtomicBool, atomic::Ordering};
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&daemon_db, "hub-test")
            .expect("the hub's marker");
        let present = Arc::new(AtomicBool::new(false));
        let performed: Arc<Mutex<Vec<String>>> = Arc::default();
        let route = {
            let (present, performed) = (Arc::clone(&present), Arc::clone(&performed));
            crate::session_write::SessionWriteRoute::stubbed(
                &daemon_db,
                StubRoute(Arc::new(move |op: &SessionOp| {
                    if !present.load(Ordering::SeqCst) {
                        return Err(Unavailable("no daemon in this test".to_string()));
                    }
                    let SessionOp::Registry(op) = op else {
                        return Ok(SessionWriteReply::Done);
                    };
                    let name = serde_json::to_value(op).expect("encode")["registry"]
                        .as_str()
                        .unwrap_or("?")
                        .to_string();
                    performed.lock().expect("lock").push(name);
                    Ok(SessionWriteReply::Registry {
                        value: serde_json::Value::Bool(true),
                    })
                })),
            )
        };
        let id = "ses-r1-absent";
        let launch = LaunchAccountAffinity::on_hub_through(&daemon_db, Some(id), route);
        let started = std::time::Instant::now();
        assert!(launch.record().await.is_none(), "no daemon: no row");
        let record = SessionRecord::new(id, "paused", "2026-12-09T00:00:00Z");
        let dir_credentials = tempfile::tempdir().expect("credentials");
        let (config, _unused) =
            continuation_fixture(dir_credentials.path(), &["persisted"], "persisted", &[]).await;
        let mut resumed = record.clone();
        resumed.associated_account = Some("persisted".to_string());
        let none = ah_credentials::InMemoryLimitSnapshots::new();
        let rebind = launch
            .rebind_continuation(
                &resumed,
                &config,
                &AgentSoftware::Claude,
                &LiveSessionCounts::new(),
                &none,
            )
            .await;
        assert!(rebind.is_err(), "the re-bind fails at once: {rebind:?}");
        launch.mark_live(id).await;
        // The binding is not a blind record: with no daemon it fails at once,
        // with the error that refuses the launch, and is never replayed.
        let binding = launch
            .record_launch(
                &record,
                &Account::new("persisted".to_string(), AgentSoftware::Claude),
                None,
                &[],
            )
            .await
            .expect_err("no daemon on a hub: the binding cannot be checked");
        assert!(binding_error_refuses_launch(&binding), "{binding:#}");
        launch
            .record_workspace_facts(&record, &ah_domain_types::WorkspaceFacts::default())
            .await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "nothing waited for the daemon: {:?}",
            started.elapsed()
        );
        // The daemon comes back: only the queued record is performed.
        present.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while performed.lock().expect("lock").is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let performed = performed.lock().expect("lock").clone();
        assert_eq!(performed, vec!["record_workspace_facts".to_string()]);
        assert!(
            !daemon_db.exists(),
            "the launch created daemon.sqlite on a hub"
        );
    }

    /// SDS7 on a PostgreSQL hub: a binding the session's governing data
    /// sources refuse comes back from the daemon as that refusal, so the
    /// launch is refused exactly as over its own file (`start.rs` refuses a
    /// launch whose binding error is `ah_local_db::Error::DataSourcePolicy`),
    /// and the hub's row is left unbound.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_binding_the_data_sources_refuse_on_a_postgres_hub_refuses_the_launch() {
        let id = "ses-r1-refused";
        let (_dir, daemon_db, hub, route) = postgres_hub(id, "running").await;
        let launch = LaunchAccountAffinity::on_hub_through(&daemon_db, Some(id), route);
        let record = launch.record().await.expect("the hub's row");
        let excluding = vec![ah_domain_types::DataSourceGovernance {
            source: "directory:fixture-notes".to_string(),
            allowed_providers: None,
            allowed_accounts: Some(vec!["claude:fixture-home-account".to_string()]),
        }];
        let refused = launch
            .record_remote_launch(
                &record,
                "fixture-proxy-account",
                AgentSoftware::Claude,
                &excluding,
            )
            .await
            .expect_err("the hub's store refuses the binding");
        assert!(
            refused.chain().any(|cause| matches!(
                cause.downcast_ref::<ah_local_db::Error>(),
                Some(ah_local_db::Error::DataSourcePolicy(_))
            )),
            "the refusal must reach the launch as itself: {refused:#}"
        );
        let store = SessionStore::for_database(&hub, &TenantContext::default());
        let row = store.get(id).await.expect("read").expect("the row");
        assert_eq!(row.associated_account, None, "no binding is left behind");
        assert!(
            !daemon_db.exists(),
            "the launch created daemon.sqlite on a hub"
        );
    }

    /// Which failures to record a launch's binding refuse the launch
    /// (`start.rs`): a data-source policy refusal and an unchecked binding on
    /// a hub do; any other failure (the file could not be written) does not.
    #[test]
    fn a_binding_refused_or_unchecked_on_a_hub_refuses_the_launch() {
        let refused = anyhow::Error::new(ah_local_db::Error::DataSourcePolicy(
            ah_domain_types::DisjointDataSourcePolicy {
                source: "directory:fixture".to_string(),
                reason: ah_domain_types::DisjointDataSourceReason::NoBoundAccount,
            },
        ))
        .context("recording the session's account binding");
        assert!(binding_error_refuses_launch(&refused));
        let unchecked = anyhow::Error::new(BindingUncheckedOnHub("no daemon answered".into()))
            .context("recording the session's account binding");
        assert!(binding_error_refuses_launch(&unchecked));
        let degraded = anyhow::anyhow!("database is locked")
            .context("recording the session's account binding");
        assert!(!binding_error_refuses_launch(&degraded));
    }

    /// R3: on a PostgreSQL hub a session's cost lineage is resolved from the
    /// hub's session events through the daemon: the viewed session resumes
    /// the native session an earlier hub session reported, whose usage is in
    /// the lineage. `daemon.sqlite` is never opened or created.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn the_cost_lineage_on_a_postgres_hub_is_read_through_the_daemon() {
        let earlier = "ses-r3-earlier";
        let (_dir, daemon_db, hub, _route) = postgres_hub(earlier, "completed").await;
        let events = ah_local_db::session_events::SessionEventStore::new(hub.pool());
        let report = ah_rest_api_contract::SessionEvent::AgentSessionReport(
            ah_rest_api_contract::SessionAgentSessionReportEvent {
                agent: b"claude".to_vec(),
                native_session_id: b"n-hub-1".to_vec(),
                total_cost_micro_usd: Some(500_000),
                resumed: false,
                timestamp: 1_794_312_000_000,
                source: b"status-line".to_vec(),
            },
        );
        let usage = ah_rest_api_contract::SessionEvent::LlmUsage(
            ah_rest_api_contract::SessionLlmUsageEvent {
                request_id: b"req-1".to_vec(),
                role: b"main".to_vec(),
                model: b"claude-opus-5-5".to_vec(),
                usage: Some(std::sync::Arc::new(ah_rest_api_contract::TokenUsage {
                    input_tokens: Some(1_000),
                    output_tokens: Some(100),
                    ..ah_rest_api_contract::TokenUsage::default()
                })),
                source: b"local-proxy".to_vec(),
                started_at_ms: 1_794_311_990_000,
                completed_at_ms: 1_794_312_000_000,
                timestamp: 1_794_312_000,
                ..Default::default()
            },
        );
        for event in [&report, &usage] {
            let (kind, payload) =
                ah_rest_api_contract::durable_session_event(event).expect("contract JSON");
            events.append(earlier, &kind, Some(&payload)).await.expect("append on the hub");
        }
        let writer =
            crate::daemon::session_writer::DaemonSessionWriter::for_hub(&daemon_db, hub.clone());
        let registry = InProcessRegistry {
            writer,
            database: daemon_db.clone(),
            runtime: tokio::runtime::Handle::current(),
        };
        let native_ids = std::collections::BTreeSet::from(["n-hub-1".to_string()]);
        assert!(ah_server::session_registry_reader::registry_is_the_daemons(
            &daemon_db
        ));
        let lineage = ah_tui::lineage::resolve_lineage_at(
            &daemon_db,
            Some(&registry),
            "ses-r3-viewed",
            &native_ids,
            true,
        )
        .await
        .expect("a lineage");
        assert_eq!(lineage.sessions, 1, "{lineage:?}");
        assert!(lineage.api_equivalent_usd > 0.0, "{lineage:?}");
        assert!(
            !daemon_db.exists(),
            "the lineage opened daemon.sqlite on a hub"
        );
    }

    /// A hub's daemon that does not answer.
    #[derive(Debug)]
    struct NoDaemonRegistry;

    #[async_trait::async_trait]
    impl ah_server::session_registry_reader::RegistryReader for NoDaemonRegistry {
        async fn read(
            &self,
            _op: &crate::session_write::RegistryOp,
        ) -> std::result::Result<serde_json::Value, String> {
            Err("no daemon is running".to_string())
        }
    }

    /// R3: on a hub whose daemon does not answer, the lineage is shown as
    /// unavailable, never as a local or an empty lineage (hub-ha, 2026-12-10),
    /// whether or not the agent was resumed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unreadable_lineage_on_a_hub_is_unavailable_not_empty() {
        let dir = tempfile::tempdir().expect("state directory");
        let daemon_db = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&daemon_db, "hub-test")
            .expect("the hub's marker");
        let native_ids = std::collections::BTreeSet::from(["n-1".to_string()]);
        for resumed in [false, true] {
            let lineage = ah_tui::lineage::resolve_lineage_at(
                &daemon_db,
                Some(&NoDaemonRegistry),
                "ses-r3-absent",
                &native_ids,
                resumed,
            )
            .await
            .expect("a lineage that says it is unavailable");
            assert!(lineage.unavailable, "{lineage:?}");
        }
        assert!(!daemon_db.exists());
    }

    /// R4: on a PostgreSQL hub a sub-session's spawn parentage is recorded on
    /// its row in the hub's database through the daemon, and
    /// `daemon.sqlite` is never opened or created.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sub_sessions_parentage_on_a_postgres_hub_is_recorded_through_the_daemon() {
        let parent = "ses-r4-parent";
        let (_dir, daemon_db, hub, route) = postgres_hub(parent, "running").await;
        let handle = crate::run_sessions::RunSessions::registry_handle_with(
            &daemon_db,
            "sub-session-reporting",
            route,
        )
        .expect("the hub's marker makes a hub handle");
        let child = crate::sub_session_reporting::record_parentage_at(
            &daemon_db,
            Some(&handle),
            Some("ses-r4-child"),
            vec![parent.to_string()],
            None,
            "/work/ses-r4".to_string(),
        )
        .await
        .expect("the parentage is recorded")
        .expect("a session to report on");
        assert_eq!(
            child,
            ("ses-r4-child".to_string(), vec![parent.to_string()])
        );
        let store = SessionStore::for_database(&hub, &TenantContext::default());
        let row = store.get("ses-r4-child").await.expect("read").expect("the hub's row");
        assert_eq!(
            ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref()).ids(),
            &[parent.to_string()]
        );
        assert_eq!(row.workspace_path.as_deref(), Some("/work/ses-r4"));
        assert!(
            !daemon_db.exists(),
            "the parentage opened daemon.sqlite on a hub"
        );
    }
}
