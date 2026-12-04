// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session side of the automated credential switcher's rate/usage-limit
//! wait-out (`RAR-AREQ8`) and policy-filtered runtime switching (`RAR-AREQ4`),
//! milestone `RAR5`.
//!
//! - [`RateLimitWaitPolicy`]: the wait-out threshold $N$
//!   (`[credentials.switching] wait-out-session-limit-up-to`,
//!   `--wait-out-session-limit-up-to`, `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`)
//!   and the agent's in-flight hold limit $T_{\text{client\_max}}(\text{agent})$.
//! - [`client_hold_limit`]: $T_{\text{client\_max}}$ per agent, from the dated
//!   real-agent F8 measurements recorded in
//!   `specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`.
//! - [`SessionAccountBinding`]: the Agent Harbor session a proxy session
//!   serves (its id, the daemon database, its bound account and its
//!   repository LLM policy), sent by `ah agent start` in `/prepare-session`.
//! - [`SessionAccountLedger`]: the durable side — the session row's
//!   `associated_account`, its lifecycle events, and parking — written through
//!   `ah-local-db` into the daemon database the session lives in.

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::{
    AccountLineageReason, AgentSoftware, RateLimitWaitMode, RateLimitWaitOutcome,
    SessionAccountEvent, account_label,
};
use ah_local_db::{Database, SessionEventStore, SessionStore, TenantContext, TenantId};
use ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC;
use anyhow::{Context, Result};

/// The wait-out threshold $N$ when no layer configures
/// `wait-out-session-limit-up-to`: the value the specs use throughout
/// (`specs/Configuration.md` § `[credentials.switching]`).
pub const DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO: Duration = Duration::from_secs(15 * 60);

/// Margin kept below a measured client timeout: a request is never held so
/// close to the agent's own deadline that a slow replay would cross it.
pub const CLIENT_HOLD_SAFETY_MARGIN: Duration = Duration::from_secs(30);

/// A real agent's measured client behaviour under a held in-flight request
/// (scenario F8: the request is held before it is forwarded upstream, for
/// $\Delta t \in \{60, 180, 600, 900\}$ s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasuredClientTimeout {
    /// The agent abandoned the held request (and retried) after this long.
    AbandonsAfter(Duration),
    /// The agent waited out every hold up to this long and completed on the
    /// held request's answer; its real limit is at least this.
    SurvivesAtLeast(Duration),
}

/// One dated calibration row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientTimeoutCalibration {
    /// The agent.
    pub agent: AgentSoftware,
    /// The measured agent version.
    pub version: &'static str,
    /// What was measured.
    pub measured: MeasuredClientTimeout,
    /// When and where (`YYYY-MM-DD host`).
    pub measured_on: &'static str,
}

/// The real-agent F8 calibration (`specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`
/// § F8 findings), measured with `just probe-account-cache-affinity agent-hold`.
/// Agents without a row are never held in flight: a hold past an unmeasured
/// client timeout would turn a planned wait into an agent-visible failure, so
/// their wait-outs park the session instead.
pub const CLIENT_TIMEOUT_CALIBRATION: &[ClientTimeoutCalibration] = &[
    ClientTimeoutCalibration {
        agent: AgentSoftware::Claude,
        version: "2.1.300",
        // Six holds of 600 s and 900 s (three each): the agent abandoned the
        // held request and retried after 358.5-360.3 s (600 s: 360.3, 359.1,
        // 359.3; 900 s: 359.6, 358.5, 359.7); the shortest, floored, is kept.
        measured: MeasuredClientTimeout::AbandonsAfter(Duration::from_secs(358)),
        measured_on: "2026-10-16 m3",
    },
    ClientTimeoutCalibration {
        agent: AgentSoftware::Codex,
        version: "0.162.1",
        // Holds of 60, 180, 600 and 900 s: every held request was answered and
        // the turn completed (over the HTTPS transport; see the F8 findings).
        measured: MeasuredClientTimeout::SurvivesAtLeast(Duration::from_secs(900)),
        measured_on: "2026-10-16 m3",
    },
];

/// $T_{\text{client\_max}}(\text{agent})$ as a hold limit: the longest the
/// proxy holds the agent's in-flight request through a wait-out.
///
/// A measured abandonment time keeps [`CLIENT_HOLD_SAFETY_MARGIN`] below it; a
/// measured survival is a proven-safe hold as it stands. Unmeasured agents get
/// zero (always park).
pub fn client_hold_limit(agent: AgentSoftware) -> Duration {
    match CLIENT_TIMEOUT_CALIBRATION.iter().find(|row| row.agent == agent) {
        Some(row) => match row.measured {
            MeasuredClientTimeout::AbandonsAfter(timeout) => {
                timeout.saturating_sub(CLIENT_HOLD_SAFETY_MARGIN)
            }
            MeasuredClientTimeout::SurvivesAtLeast(survived) => survived,
        },
        None => Duration::ZERO,
    }
}

/// The wait-out policy of one proxy session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitWaitPolicy {
    /// $N$: wait a limit out when its reset is at most this far away. Zero
    /// always switches when a permitted alternate exists.
    pub wait_out_up_to: Duration,
    /// $T_{\text{client\_max}}(\text{agent})$: a wait-out up to this long holds
    /// the in-flight request; a longer one parks the session `Dormant`.
    pub client_hold_limit: Duration,
}

impl Default for RateLimitWaitPolicy {
    fn default() -> Self {
        Self {
            wait_out_up_to: DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO,
            client_hold_limit: Duration::ZERO,
        }
    }
}

impl RateLimitWaitPolicy {
    /// The policy for `agent` with threshold `wait_out_up_to`.
    pub fn for_agent(agent: Option<AgentSoftware>, wait_out_up_to: Duration) -> Self {
        Self {
            wait_out_up_to,
            client_hold_limit: agent.map(client_hold_limit).unwrap_or(Duration::ZERO),
        }
    }
}

/// The `/prepare-session` `rate_limit_wait_out` object.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct RateLimitWaitSettings {
    /// The resolved `wait-out-session-limit-up-to`, in seconds (`None`: the
    /// default).
    #[serde(default)]
    pub wait_out_session_limit_up_to_secs: Option<u64>,
    /// The agent the session runs, whose calibrated hold limit applies.
    #[serde(default)]
    pub agent: Option<AgentSoftware>,
}

impl RateLimitWaitSettings {
    /// The policy these settings describe.
    pub fn policy(&self) -> RateLimitWaitPolicy {
        RateLimitWaitPolicy::for_agent(
            self.agent,
            self.wait_out_session_limit_up_to_secs
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO),
        )
    }
}

/// The Agent Harbor session a proxy session serves (`/prepare-session`
/// `session_account_binding`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct SessionAccountBinding {
    /// The session's id (`SessionRecord.id`), when the launch has one.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The daemon database the session row lives in.
    #[serde(default)]
    pub database: Option<PathBuf>,
    /// The session's organization (the single-user default tenant when
    /// absent).
    #[serde(default)]
    pub org_id: Option<String>,
    /// The account the session is bound to (`associated_account`); the
    /// primary credential of the proxy session.
    #[serde(default)]
    pub associated_account: Option<String>,
    /// That account's upstream provider (`anthropic`, `openai`, …).
    #[serde(default)]
    pub provider: Option<String>,
    /// $\text{EffectiveAccounts}(S)$ as account labels; `None` is
    /// unrestricted. Every runtime switch stays inside it.
    #[serde(default)]
    pub permitted_accounts: Option<Vec<String>>,
    /// `preferred-accounts`, best first: permitted alternates are ranked by
    /// it before their launch priority.
    #[serde(default)]
    pub preferred_accounts: Vec<String>,
    /// This device's id (`ah_device_id`), stamped on the limit observations
    /// the proxy records from response headers into `database`
    /// (`specs/Account-Limits-Dashboard.md` § Rank 1). Without it the proxy
    /// records none.
    #[serde(default)]
    pub device_id: Option<String>,
    /// SDS7: the session's data-source governing set (the sources whose
    /// content is in its transcript, with the governance each imposed). Every
    /// runtime switch stays inside all of them. Refreshed from the session row
    /// before each switch decision
    /// ([`SessionAccountLedger::governing_data_sources`]), because a source read
    /// after launch adds to it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub governing_data_sources: Vec<ah_domain_types::DataSourceGovernance>,
    /// Account Limits Dashboard AL26: where the session's limit recorder
    /// reports breakage (the daemon's outbox route and the launch's GUI
    /// token), handed over only while the operator's consent gate is on and
    /// only with a recorder (`device_id`). Without it the session reports
    /// nothing, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakage_outbox: Option<crate::breakage_outbox::BreakageOutboxCoordinates>,
}

impl SessionAccountBinding {
    /// Whether the session's repository LLM policy and its data-source
    /// governing set let `account` receive its requests.
    pub fn permits(&self, account: &str) -> bool {
        let label = account_label(account);
        self.permitted_accounts.as_ref().is_none_or(|permitted| {
            permitted.iter().any(|name| name == account || account_label(name) == label)
        }) && self
            .governing_data_sources
            .iter()
            .all(|governance| governance.permits(Some(account), self.provider.as_deref()))
    }

    /// The `preferred-accounts` tier of `account` (lower is preferred; every
    /// account outside the list shares the last tier).
    pub fn preference_tier(&self, account: &str) -> usize {
        let label = account_label(account);
        self.preferred_accounts
            .iter()
            .position(|name| name == account || account_label(name) == label)
            .unwrap_or(self.preferred_accounts.len())
    }
}

/// The durable record of one session's account: its row in the daemon
/// database and its durable event log.
#[derive(Debug, Clone)]
pub struct SessionAccountLedger {
    database: LedgerDatabase,
    tenant: TenantContext,
    session_id: String,
    /// While a daemon runs it performs the writes (RA-M1b S3b); `None` for a
    /// ledger over a database the caller opened.
    route: Option<crate::session_ledger_wire::LedgerRoute>,
}

/// The database a ledger writes: one opened by the caller, or the file at a
/// path, opened on the ledger's first use (RA-M1b S3). A session that never
/// switches accounts or waits out a limit never opens the file, and one that
/// does keeps no connection while idle.
#[derive(Debug, Clone)]
enum LedgerDatabase {
    Open(Database),
    OnFirstUse {
        path: std::path::PathBuf,
        cell: std::sync::Arc<tokio::sync::OnceCell<Database>>,
    },
}

impl LedgerDatabase {
    async fn get(&self) -> Result<&Database> {
        match self {
            Self::Open(database) => Ok(database),
            Self::OnFirstUse { path, cell } => {
                // FHA-M4: on a hub whose state is in PostgreSQL the file holds
                // no session row; no daemon answering is a failure here, said
                // once per process, and the file is never created
                // (`specs/Auto-Daemonization.md` § "Work that runs once per
                // host"). Not retried: the proxy's requests must not wait.
                if let Some(why) =
                    ah_notification_routing::queue_location::writer_hub_reason(path, |name| {
                        std::env::var(name).ok()
                    })
                {
                    static SAID: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        tracing::warn!(
                            "no daemon performs the session-account ledger's writes, and {why}; \
                             they fail rather than write {}",
                            path.display()
                        );
                    }
                    anyhow::bail!(
                        "no daemon performs the session-account ledger's write, and {why}, so it \
                         is not written to {}",
                        path.display()
                    );
                }
                cell.get_or_try_init(|| async {
                    // At most two connections, none kept while idle: the
                    // proxy runs for hours and writes here a few times.
                    let config = ah_local_db::PoolConfig {
                        min_connections: 0,
                        max_connections: 2,
                        idle_timeout: Some(5),
                        ..ah_local_db::PoolConfig::default()
                    };
                    Database::open_sqlite_path(path, &config).await.with_context(|| {
                        format!(
                            "open the session registry {} for the session's account",
                            path.display()
                        )
                    })
                })
                .await
            }
        }
    }
}

impl SessionAccountLedger {
    /// Open the ledger `binding` names. `Ok(None)` when the binding has no
    /// session or database (a proxy session outside any Agent Harbor
    /// session): runtime switching still works, but nothing is persisted and
    /// a wait-out that needs parking is surfaced to the agent instead.
    pub async fn open(binding: &SessionAccountBinding) -> Result<Option<Self>> {
        let (Some(session_id), Some(path)) = (&binding.session_id, &binding.database) else {
            return Ok(None);
        };
        let database = LedgerDatabase::OnFirstUse {
            path: path.clone(),
            cell: std::sync::Arc::new(tokio::sync::OnceCell::new()),
        };
        let tenant = match binding.org_id.as_deref() {
            Some(org) => TenantContext::new(
                TenantId::new(org).with_context(|| format!("invalid organization id {org:?}"))?,
            ),
            None => TenantContext::default(),
        };
        Ok(Some(Self {
            database,
            tenant,
            session_id: session_id.clone(),
            route: Some(crate::session_ledger_wire::LedgerRoute::for_database(path)),
        }))
    }

    /// A ledger over an already open database (tests and in-process hosts).
    pub fn with_database(database: Database, tenant: TenantContext, session_id: String) -> Self {
        Self {
            database: LedgerDatabase::Open(database),
            tenant,
            session_id,
            route: None,
        }
    }

    /// The session.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Send `op` to the daemon when one performs it: `None` means the caller
    /// writes the file itself (no daemon, or one that declines).
    async fn routed(
        &self,
        op: crate::session_ledger_wire::LedgerOp,
    ) -> Option<crate::session_ledger_wire::LedgerReply> {
        let route = self.route.as_ref()?;
        match route.call(&self.session_id, Some(self.tenant.org_id().as_str()), op).await {
            Ok(reply) => Some(reply),
            Err(unavailable) => {
                tracing::debug!(
                    session_id = %self.session_id,
                    "no daemon performs the ledger write ({}); writing the registry directly",
                    unavailable.0
                );
                None
            }
        }
    }

    /// Atomically re-bind the session to `to_account` (its row's
    /// `associated_account` and lineage, under the row lock) and record
    /// `SessionAccountSwitched`. Through the daemon while one runs.
    pub async fn record_switch(
        &self,
        to_account: &str,
        provider: Option<&str>,
        reason: AccountLineageReason,
        at_ms: u64,
    ) -> Result<Option<String>> {
        use crate::session_ledger_wire::{LedgerOp, LedgerReply};
        let op = LedgerOp::RecordSwitch {
            to_account: to_account.to_string(),
            provider: provider.map(str::to_owned),
            reason,
            at_ms,
        };
        match self.routed(op).await {
            Some(LedgerReply::Previous(previous)) => Ok(previous),
            Some(LedgerReply::PolicyRefused(policy)) => Err(anyhow::Error::new(
                ah_local_db::Error::DataSourcePolicy(policy),
            )),
            Some(LedgerReply::Failed { message }) => Err(anyhow::anyhow!(message)),
            Some(other) => Err(anyhow::anyhow!("unexpected ledger reply {other:?}")),
            None => self.record_switch_directly(to_account, provider, reason, at_ms).await,
        }
    }

    /// SDS7: the session's data-source governing set as the session row holds
    /// it now (a source the agent read after launch is in it).
    pub async fn governing_data_sources(
        &self,
    ) -> Result<Vec<ah_domain_types::DataSourceGovernance>> {
        use crate::session_ledger_wire::{LedgerOp, LedgerReply};
        match self.routed(LedgerOp::GoverningDataSources).await {
            Some(LedgerReply::Sources(sources)) => Ok(sources),
            Some(LedgerReply::Failed { message }) => Err(anyhow::anyhow!(message)),
            Some(other) => Err(anyhow::anyhow!("unexpected ledger reply {other:?}")),
            None => self.governing_data_sources_directly().await,
        }
    }

    /// Record `SessionWaitingForRateLimitReset` for an in-flight hold.
    pub async fn record_waiting(&self, wait: &SessionAccountEvent, at_ms: u64) -> Result<()> {
        use crate::session_ledger_wire::{LedgerOp, LedgerReply};
        let op = LedgerOp::RecordWaiting {
            wait: wait.clone(),
            at_ms,
        };
        match self.routed(op).await {
            Some(LedgerReply::Done) => Ok(()),
            Some(LedgerReply::Failed { message }) => Err(anyhow::anyhow!(message)),
            Some(other) => Err(anyhow::anyhow!("unexpected ledger reply {other:?}")),
            None => self.record_waiting_directly(wait, at_ms).await,
        }
    }

    /// Record `SessionRateLimitWaitCompleted`.
    pub async fn record_wait_completed(
        &self,
        account: &str,
        outcome: RateLimitWaitOutcome,
        at_ms: u64,
    ) -> Result<()> {
        use crate::session_ledger_wire::{LedgerOp, LedgerReply};
        let op = LedgerOp::RecordWaitCompleted {
            account: account.to_string(),
            outcome,
            at_ms,
        };
        match self.routed(op).await {
            Some(LedgerReply::Done) => Ok(()),
            Some(LedgerReply::Failed { message }) => Err(anyhow::anyhow!(message)),
            Some(other) => Err(anyhow::anyhow!("unexpected ledger reply {other:?}")),
            None => self.record_wait_completed_directly(account, outcome, at_ms).await,
        }
    }

    /// Park the session `Dormant` until the reset `wait` names; the daemon's
    /// wake-up worker resumes it on the same account at that time.
    pub async fn park(&self, wait: &SessionAccountEvent, at_ms: u64) -> Result<bool> {
        use crate::session_ledger_wire::{LedgerOp, LedgerReply};
        let op = LedgerOp::Park {
            wait: wait.clone(),
            at_ms,
        };
        match self.routed(op).await {
            Some(LedgerReply::Parked(parked)) => Ok(parked),
            Some(LedgerReply::Failed { message }) => Err(anyhow::anyhow!(message)),
            Some(other) => Err(anyhow::anyhow!("unexpected ledger reply {other:?}")),
            None => self.park_directly(wait, at_ms).await,
        }
    }

    async fn store(&self) -> Result<SessionStore> {
        Ok(SessionStore::for_database(
            self.database.get().await?,
            &self.tenant,
        ))
    }

    async fn events(&self) -> Result<SessionEventStore<'_>> {
        Ok(SessionEventStore::for_database(
            self.database.get().await?,
            self.tenant.org_id().as_str(),
        ))
    }

    /// Atomically re-bind the session to `to_account` (its row's
    /// `associated_account` and lineage, under the row lock) and record
    /// `SessionAccountSwitched`.
    pub async fn record_switch_directly(
        &self,
        to_account: &str,
        provider: Option<&str>,
        reason: AccountLineageReason,
        at_ms: u64,
    ) -> Result<Option<String>> {
        let previous = self
            .store()
            .await?
            .record_account_switch(&self.session_id, to_account, provider, reason, at_ms)
            .await
            .context("record the session's new associated_account")?;
        let event = SessionAccountEvent::SessionAccountSwitched {
            from_account: previous.clone(),
            to_account: to_account.to_string(),
            provider: provider.map(str::to_owned),
            reason,
        };
        self.events()
            .await?
            .append_account_event(DURABLE_ACCOUNT_EVENT_CODEC, &self.session_id, &event, at_ms)
            .await
            .context("record SessionAccountSwitched")?;
        Ok(previous)
    }

    /// SDS7: the session's data-source governing set as the session row holds
    /// it now (a source the agent read after launch is in it).
    pub async fn governing_data_sources_directly(
        &self,
    ) -> Result<Vec<ah_domain_types::DataSourceGovernance>> {
        Ok(self
            .store()
            .await?
            .account_affinity(&self.session_id)
            .await
            .context("read the session's data-source governing set")?
            .map(|affinity| affinity.governing_data_sources)
            .unwrap_or_default())
    }

    /// Record `SessionWaitingForRateLimitReset` for an in-flight hold.
    pub async fn record_waiting_directly(
        &self,
        wait: &SessionAccountEvent,
        at_ms: u64,
    ) -> Result<()> {
        self.events()
            .await?
            .append_account_event(DURABLE_ACCOUNT_EVENT_CODEC, &self.session_id, wait, at_ms)
            .await
            .context("record SessionWaitingForRateLimitReset")?;
        Ok(())
    }

    /// Record `SessionRateLimitWaitCompleted`.
    pub async fn record_wait_completed_directly(
        &self,
        account: &str,
        outcome: RateLimitWaitOutcome,
        at_ms: u64,
    ) -> Result<()> {
        ah_local_db::complete_rate_limit_wait(
            &self.events().await?,
            DURABLE_ACCOUNT_EVENT_CODEC,
            &self.session_id,
            account,
            outcome,
            at_ms,
        )
        .await
        .context("record SessionRateLimitWaitCompleted")?;
        Ok(())
    }

    /// Park the session `Dormant` until the reset `wait` names; the daemon's
    /// wake-up worker resumes it on the same account at that time.
    pub async fn park_directly(&self, wait: &SessionAccountEvent, at_ms: u64) -> Result<bool> {
        debug_assert!(matches!(
            wait,
            SessionAccountEvent::SessionWaitingForRateLimitReset {
                mode: RateLimitWaitMode::ParkDormant,
                ..
            }
        ));
        ah_local_db::park_session_for_rate_limit(
            &self.store().await?,
            &self.events().await?,
            DURABLE_ACCOUNT_EVENT_CODEC,
            &self.session_id,
            wait,
            at_ms,
        )
        .await
        .context("park the session until its rate-limit reset")
    }
}

/// SDS7: whether `error` (from [`SessionAccountLedger::record_switch`]) is the
/// session row refusing the switch because the new account is outside a data
/// source in the session's governing set (`disjoint-data-source-policy`), as
/// opposed to a failure to write.
pub fn is_data_source_policy_refusal(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ah_local_db::Error>(),
            Some(ah_local_db::Error::DataSourcePolicy(_))
        )
    })
}

/// The current Unix time in milliseconds.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FHA-M4: on a hub whose state is in PostgreSQL, with no daemon
    /// performing the ledger's writes, a ledger operation fails at once and
    /// never creates `daemon.sqlite`.
    #[tokio::test]
    async fn on_a_hub_with_no_daemon_the_ledger_fails_and_makes_no_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&path, "hub-test")
            .expect("the hub's marker");
        let ledger = SessionAccountLedger::open(&SessionAccountBinding {
            session_id: Some("ses-hub".to_string()),
            database: Some(path.clone()),
            ..SessionAccountBinding::default()
        })
        .await
        .expect("open")
        .expect("a ledger");
        let started = std::time::Instant::now();
        assert!(ledger.governing_data_sources().await.is_err());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the ledger did not wait: {:?}",
            started.elapsed()
        );
        assert!(!path.exists(), "the ledger made {}", path.display());
    }

    #[test]
    fn hold_limits_follow_the_calibration() {
        assert_eq!(
            client_hold_limit(AgentSoftware::Claude),
            Duration::from_secs(358) - CLIENT_HOLD_SAFETY_MARGIN
        );
        assert_eq!(
            client_hold_limit(AgentSoftware::Codex),
            Duration::from_secs(900)
        );
        assert_eq!(client_hold_limit(AgentSoftware::Gemini), Duration::ZERO);
        assert_eq!(
            RateLimitWaitSettings::default().policy(),
            RateLimitWaitPolicy {
                wait_out_up_to: DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO,
                client_hold_limit: Duration::ZERO,
            }
        );
    }

    #[test]
    fn binding_permits_and_ranks_by_label() {
        let binding = SessionAccountBinding {
            permitted_accounts: Some(vec!["codex:corp-a".into(), "corp-b".into()]),
            preferred_accounts: vec!["corp-b".into()],
            ..SessionAccountBinding::default()
        };
        assert!(binding.permits("corp-a"));
        assert!(binding.permits("corp-b"));
        assert!(!binding.permits("personal"));
        assert_eq!(binding.preference_tier("corp-b"), 0);
        assert_eq!(binding.preference_tier("corp-a"), 1);
        assert!(SessionAccountBinding::default().permits("anything"));
    }

    /// RA-M1b S3: a ledger opened from a binding holds no connection and
    /// creates no file until it writes; the first write opens the file.
    #[tokio::test]
    async fn a_ledger_opens_its_database_on_the_first_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        let binding = SessionAccountBinding {
            session_id: Some("session-ledger".into()),
            database: Some(path.clone()),
            ..SessionAccountBinding::default()
        };
        let ledger = SessionAccountLedger::open(&binding)
            .await
            .expect("a ledger opens")
            .expect("a binding with a session and a database has one");
        assert!(!path.exists(), "opening the ledger touched the file");
        // The first use opens (and migrates) the file; there is no such session
        // row, so the read finds an empty governing set.
        let sources = ledger.governing_data_sources().await.expect("the read opens the file");
        assert!(sources.is_empty());
        assert!(path.exists(), "the first use opened the file");
    }
}
