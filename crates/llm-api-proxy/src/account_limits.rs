// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passive recording of provider limit headers (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 1: passive recording in the proxy"; milestone AL2 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every provider response the proxy relays, successful or not, carries the
//! account's limit state in its headers at no extra request cost. An
//! [`AccountLimitRecorder`] reads them with the shared header table
//! ([`ah_account_limits::parse_limit_headers`]), attributes the windows to the
//! account the proxy injected for that request, and hands them to an
//! [`AccountLimitSink`]:
//!
//! * **(a) [`DaemonDatabaseSink`]**: a direct write to the daemon database
//!   the session binding names (`SessionAccountBinding::database`), the same
//!   database `SessionAccountLedger` writes;
//! * (b) a buffered flush to the daemon's ingest route (AL15) and (c) the
//!   remote proxy's server ingest (AL17) come later. Until then a proxy
//!   session whose binding names no database records nothing.
//!
//! The parse runs on the response path (it is a few map lookups); the write
//! is spawned off it. A sink failure is logged at debug level and never
//! changes the proxied request's status, body or outcome.
//!
//! Only the header table's numbers, statuses and the Codex limit name are
//! recorded; no authorization header, cookie or body reaches the sink.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use ah_account_limits::{
    CredentialShape, ObservedAccount, WindowObservation, account_id, limit_provider_for,
    parse_limit_headers,
};
use ah_domain_types::{AgentSoftware, account_label};
use ah_local_db::{AccountLimitStore, Database, PoolConfig};
use anyhow::Context as _;
use futures::future::BoxFuture;
use tracing::debug;

use crate::rate_limit_wait::SessionAccountBinding;

/// Where the observations of a proxy session go (spec § Rank 1, "Sink").
pub trait AccountLimitSink: Send + Sync + fmt::Debug {
    /// Store `observations`, all made by this proxy's device. An error is
    /// only logged by the caller.
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>>;
}

/// Sink (a): a direct write to the daemon database the session binding
/// names. The database is opened, and migrated, on the first write; a
/// failed open is retried on the next response.
#[derive(Debug)]
pub struct DaemonDatabaseSink {
    path: PathBuf,
    org_id: String,
    database: tokio::sync::OnceCell<Database>,
}

impl DaemonDatabaseSink {
    /// A sink writing to the SQLite daemon database at `path`, under
    /// organization `org_id`.
    pub fn new(path: PathBuf, org_id: String) -> Self {
        Self {
            path,
            org_id,
            database: tokio::sync::OnceCell::new(),
        }
    }

    async fn database(&self) -> anyhow::Result<&Database> {
        self.database
            .get_or_try_init(|| async {
                Database::open_sqlite_path(&self.path, &PoolConfig::default())
                    .await
                    .with_context(|| {
                        format!(
                            "open the daemon database {} for account limits",
                            self.path.display()
                        )
                    })
            })
            .await
    }
}

impl AccountLimitSink for DaemonDatabaseSink {
    fn record(&self, observations: Vec<WindowObservation>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async move {
            let database = self.database().await?;
            let store = AccountLimitStore::new(database.pool());
            for observation in &observations {
                store
                    .record_observation(&self.org_id, observation, None, unix_now_ms())
                    .await
                    .with_context(|| {
                        format!(
                            "record the {} window of {}",
                            observation.values.window_kind, observation.values.account_id
                        )
                    })?;
            }
            Ok(())
        })
    }
}

/// Records the limit headers of one proxy session's (or one MITM capture
/// process's) responses.
#[derive(Debug, Clone)]
pub struct AccountLimitRecorder {
    sink: Arc<dyn AccountLimitSink>,
    agent: AgentSoftware,
    device_id: String,
}

impl AccountLimitRecorder {
    /// A recorder for the accounts of `agent`, observed by device
    /// `device_id`, writing to `sink`.
    pub fn new(sink: Arc<dyn AccountLimitSink>, agent: AgentSoftware, device_id: String) -> Self {
        Self {
            sink,
            agent,
            device_id,
        }
    }

    /// The recorder of a `/prepare-session` session: sink (a) when the
    /// binding names the daemon database and this device, and the launcher
    /// named the agent. `None` otherwise (nothing is recorded; spec: "Until
    /// AL15 lands, a proxy with no database records nothing").
    pub fn for_session(
        binding: Option<&SessionAccountBinding>,
        agent: Option<AgentSoftware>,
    ) -> Option<Self> {
        let binding = binding?;
        let (Some(database), Some(device_id), Some(agent)) =
            (&binding.database, &binding.device_id, agent)
        else {
            debug!(
                has_database = binding.database.is_some(),
                has_device_id = binding.device_id.is_some(),
                has_agent = agent.is_some(),
                "account limits: this proxy session records no limit headers"
            );
            return None;
        };
        let org_id = binding
            .org_id
            .clone()
            .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string());
        Some(Self::new(
            Arc::new(DaemonDatabaseSink::new(database.clone(), org_id)),
            agent,
            device_id.clone(),
        ))
    }

    /// The account an observation of `account` names: `<agent>:<name>`,
    /// whether the proxy knows the account by its bare registry name
    /// (`work-a`) or by a qualified label (`claude:work-a`).
    pub fn observed_account(
        &self,
        account: &str,
        shape: Option<CredentialShape>,
    ) -> ObservedAccount {
        ObservedAccount {
            account_id: account_id(self.agent, account_label(account)),
            agent: self.agent.cli_arg().to_string(),
            limit_provider: limit_provider_for(self.agent, shape),
        }
    }

    /// The observations the limit headers of one response make, attributed
    /// to `account` (the account whose credential the request carried) and
    /// observed at `now_ms`. Pure: nothing is written.
    pub fn observations<I, N, V>(
        &self,
        account: &str,
        shape: Option<CredentialShape>,
        headers: I,
        now_ms: i64,
    ) -> Vec<WindowObservation>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let observed = self.observed_account(account, shape);
        parse_limit_headers(observed.limit_provider, headers, now_ms)
            .into_iter()
            .map(|window| window.into_observation(&observed, &self.device_id, now_ms))
            .collect()
    }

    /// Record the limit headers of one response for `account`. The headers
    /// are parsed here; the write is spawned on the current Tokio runtime
    /// and its failure logged at debug level, so the response path neither
    /// waits for nor sees the sink.
    pub fn record_response<I, N, V>(
        &self,
        account: &str,
        shape: Option<CredentialShape>,
        headers: I,
    ) where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let observations = self.observations(account, shape, headers, unix_now_ms());
        if observations.is_empty() {
            return;
        }
        let sink = Arc::clone(&self.sink);
        tokio::spawn(async move {
            let count = observations.len();
            if let Err(error) = sink.record(observations).await {
                debug!(
                    error = %format!("{error:#}"),
                    observations = count,
                    "account limits: could not record the limit headers of a proxied response"
                );
            }
        });
    }
}

fn unix_now_ms() -> i64 {
    i64::try_from(crate::rate_limit_wait::unix_now_ms()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_account_limits::{CredentialAuth, CredentialFamily, LimitProvider, WindowKind};

    /// Test-only sink: it records into memory so the pure attribution logic
    /// can be checked without a database. The database sink itself is
    /// exercised end to end in `tests/account_limits_recording.rs`.
    #[derive(Debug, Default)]
    struct MemorySink(std::sync::Mutex<Vec<WindowObservation>>);

    impl AccountLimitSink for MemorySink {
        fn record(
            &self,
            observations: Vec<WindowObservation>,
        ) -> BoxFuture<'_, anyhow::Result<()>> {
            self.0.lock().expect("sink lock").extend(observations);
            Box::pin(async { Ok(()) })
        }
    }

    fn recorder(agent: AgentSoftware) -> AccountLimitRecorder {
        AccountLimitRecorder::new(Arc::new(MemorySink::default()), agent, "device-a".into())
    }

    #[test]
    fn observations_name_the_qualified_account_and_its_provider() {
        let claude = recorder(AgentSoftware::Claude);
        let headers = [("anthropic-ratelimit-unified-5h-utilization", "0.5")];
        for label in ["work-a", "claude:work-a"] {
            let observations = claude.observations(label, None, headers, 1_000);
            assert_eq!(observations.len(), 1);
            let values = &observations[0].values;
            assert_eq!(values.account_id, "claude:work-a");
            assert_eq!(values.agent, "claude");
            assert_eq!(values.limit_provider, LimitProvider::Anthropic);
            assert_eq!(values.window_kind, WindowKind::Rolling5h);
            assert_eq!(values.device_id, "device-a");
        }

        // An API-key credential is read for API families only.
        let api_key = CredentialShape {
            family: CredentialFamily::Anthropic,
            auth: CredentialAuth::ApiKey,
        };
        let api = claude.observations(
            "work-b",
            Some(api_key),
            [
                ("anthropic-ratelimit-requests-remaining", "3"),
                ("x-codex-primary-used-percent", "10"),
            ],
            1_000,
        );
        assert_eq!(api.len(), 1);
        assert_eq!(api[0].values.limit_provider, LimitProvider::AnthropicApi);
        assert_eq!(api[0].values.window_kind, WindowKind::PerMinute);
    }

    #[test]
    fn a_session_without_database_device_or_agent_records_nothing() {
        let complete = SessionAccountBinding {
            database: Some(PathBuf::from("/nonexistent/daemon.sqlite")),
            device_id: Some("device-a".into()),
            ..SessionAccountBinding::default()
        };
        assert!(
            AccountLimitRecorder::for_session(Some(&complete), Some(AgentSoftware::Claude))
                .is_some()
        );
        assert!(AccountLimitRecorder::for_session(Some(&complete), None).is_none());
        assert!(AccountLimitRecorder::for_session(None, Some(AgentSoftware::Claude)).is_none());
        for incomplete in [
            SessionAccountBinding {
                database: None,
                ..complete.clone()
            },
            SessionAccountBinding {
                device_id: None,
                ..complete.clone()
            },
        ] {
            assert!(
                AccountLimitRecorder::for_session(Some(&incomplete), Some(AgentSoftware::Codex))
                    .is_none()
            );
        }
    }
}
