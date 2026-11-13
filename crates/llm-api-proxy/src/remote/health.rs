// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy's account health monitor
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` § Account health, decision
//! Q95): the rules of [`ah_credentials::account_health`] applied to the
//! answers the proxy sees, the second-channel checks they start, and the
//! health file `ah credentials status` reads.
//!
//! - Every provider `401` answered to an account's credential is recorded
//!   ([`AccountHealthMonitor::record_auth_failure`]), every successful
//!   answer too ([`AccountHealthMonitor::record_success`]).
//! - The first `401` of an episode starts one second-channel check, off the
//!   request path, when a [`SecondChannelCheck`] is installed; without one,
//!   "unavailable" is recorded at once and the persistence rule alone
//!   applies.
//! - Selection reads [`AccountHealthMonitor::is_unhealthy`]: an unhealthy
//!   account is held back like a limited one, and a session bound to it is
//!   moved before its next request.
//! - An account its organization refuses (RLP-AREQ7) is re-checked off the
//!   request path: [`AccountHealthMonitor::due_rechecks`] hands out the
//!   checks that are due, one in flight per account
//!   ([`RecheckTicket`]), and [`AccountHealthMonitor::finish_recheck`]
//!   records what each found. The request itself is `super::recheck`'s.
//! - Every change is written to the store's [`ACCOUNT_HEALTH_FILE`]
//!   (`ah_credentials::account_health`), which is also read back when the
//!   proxy starts, so an unhealthy mark survives a restart.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use ah_credentials::account_health::{
    ACCOUNT_HEALTH_FILE, AccountHealthBook, AccountHealthRecord, HealthSettings, HealthTransition,
    RecheckOutcome, SecondChannelCheck, SecondChannelResult, health_now_ms, read_account_health,
    write_account_health,
};
use ah_domain_types::AgentSoftware;

/// The reason `account_recovered` is logged with when a re-check ended the
/// mark (RLP-AREQ7).
pub const RECOVERED_BY_RECHECK: &str = "recheck";

/// One re-check of an account its organization refuses that has been
/// handed out, and the claim that no other starts for the account until it
/// is dropped (one in flight per account).
pub struct RecheckTicket {
    monitor: AccountHealthMonitor,
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The account's own agent.
    pub agent: AgentSoftware,
    /// The account's name.
    pub name: String,
}

impl Drop for RecheckTicket {
    fn drop(&mut self) {
        self.monitor
            .inner
            .rechecking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.account_id);
    }
}

impl std::fmt::Debug for RecheckTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecheckTicket").field("account_id", &self.account_id).finish()
    }
}

/// Shared account health of one proxy process. Cheap to clone; every clone
/// is the same monitor.
#[derive(Clone, Default)]
pub struct AccountHealthMonitor {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    book: Mutex<AccountHealthBook>,
    /// The store the health file is written to (set once, at start).
    store: OnceLock<PathBuf>,
    /// Credential-Automation's account-page check, when installed.
    second_channel: OnceLock<Arc<dyn SecondChannelCheck>>,
    /// Serializes writes: each takes the book's state when its turn comes,
    /// so the last write carries the latest state.
    write_turn: tokio::sync::Mutex<()>,
    /// The accounts with a re-check in flight ([`RecheckTicket`]).
    rechecking: Mutex<HashSet<String>>,
    /// The re-checks recorded since the start, by account id and outcome
    /// (the `account_refusal_rechecks_total` counter).
    recheck_counts: Mutex<BTreeMap<(String, RecheckOutcome), u64>>,
}

impl std::fmt::Debug for AccountHealthMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountHealthMonitor")
            .field("store", &self.inner.store.get())
            .field("second_channel", &self.inner.second_channel.get().is_some())
            .finish_non_exhaustive()
    }
}

impl AccountHealthMonitor {
    fn lock(&self) -> std::sync::MutexGuard<'_, AccountHealthBook> {
        self.inner.book.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Persist to (and first restore from) the health file of the store
    /// `dir`. Set once; a second call is ignored and returns `false`. Records
    /// already in memory win over the file's.
    pub fn attach_store(&self, dir: PathBuf) -> bool {
        let mut dropped = 0;
        if let Some(file) = read_account_health(&dir) {
            let restored = AccountHealthBook::from_file(file);
            let mut book = self.lock();
            let mut merged = restored;
            for record in book.records() {
                merged.insert_record(record.clone());
            }
            // Records the retention no longer keeps (a day for an ended
            // episode, 30 days for an ended organization refusal) go now, so
            // neither the status nor the file shows them after a restart.
            dropped = merged.prune(health_now_ms());
            *book = merged;
        }
        let attached = self.inner.store.set(dir).is_ok();
        if attached && dropped > 0 {
            self.persist();
        }
        attached
    }

    /// Check suspect accounts through `check` (Credential-Automation's
    /// account page). Set once; a second call is ignored and returns `false`.
    pub fn set_second_channel(&self, check: Arc<dyn SecondChannelCheck>) -> bool {
        self.inner.second_channel.set(check).is_ok()
    }

    /// Whether `name` of `agent` (the account's own agent) is unhealthy.
    pub fn is_unhealthy(&self, agent: AgentSoftware, name: &str) -> bool {
        self.lock().is_unhealthy(&ah_account_limits::account_id(agent, name))
    }

    /// Whether `name` of `agent` is unhealthy for a cause only an operator
    /// clears (its organization refused it): selection never offers it,
    /// not even as the load fallback.
    pub fn needs_operator(&self, agent: AgentSoftware, name: &str) -> bool {
        self.lock()
            .record(&ah_account_limits::account_id(agent, name))
            .is_some_and(AccountHealthRecord::needs_operator)
    }

    /// Every record the retention still keeps, by account id
    /// (`<agent>:<name>`), for the admin surface's status and metrics
    /// (`crate::remote::observability`).
    pub fn records(&self) -> Vec<AccountHealthRecord> {
        let now_ms = health_now_ms();
        self.lock()
            .records()
            .filter(|record| record.is_kept_at(now_ms))
            .cloned()
            .collect()
    }

    /// The re-checks due now (RLP-AREQ7) that are not already in flight:
    /// every account its organization refuses whose scheduled time has come,
    /// each claimed by a [`RecheckTicket`] that holds the account's place
    /// until it is dropped.
    pub fn due_rechecks(&self, settings: &HealthSettings) -> Vec<RecheckTicket> {
        let due = self.lock().rechecks_due(health_now_ms(), settings);
        let mut rechecking =
            self.inner.rechecking.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        due.into_iter()
            .filter_map(|account_id| {
                let (agent, name) = account_id.split_once(':')?;
                let Ok(agent) = agent.parse::<AgentSoftware>() else {
                    tracing::debug!(account = %account_id, "cannot re-check an account of an unknown agent");
                    return None;
                };
                let name = name.to_string();
                rechecking.insert(account_id.clone()).then(|| RecheckTicket {
                    monitor: self.clone(),
                    account_id,
                    agent,
                    name,
                })
            })
            .collect()
    }

    /// Record what the re-check of `ticket` found (RLP-AREQ7): `detail` is
    /// the provider's error code or HTTP status, or why the check could not
    /// be made. `restored` ends the mark (logged as `account_recovered`,
    /// reason `recheck`); the others leave it. Persists, and counts the
    /// check unless a verification had already ended the mark.
    pub fn finish_recheck(
        &self,
        ticket: RecheckTicket,
        outcome: RecheckOutcome,
        detail: &str,
        settings: &HealthSettings,
    ) -> HealthTransition {
        let now_ms = health_now_ms();
        let (transition, refused_since) = {
            let mut book = self.lock();
            let refused_since =
                book.record(&ticket.account_id).map(AccountHealthRecord::refused_since);
            (
                book.record_recheck(&ticket.account_id, outcome, Some(detail), now_ms, settings),
                refused_since,
            )
        };
        if transition == HealthTransition::Unchanged {
            return transition;
        }
        *self
            .inner
            .recheck_counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((ticket.account_id.clone(), outcome))
            .or_default() += 1;
        match transition {
            HealthTransition::Recovered => tracing::info!(
                account = %ticket.account_id,
                reason = %RECOVERED_BY_RECHECK,
                episode_secs = refused_since.map(|since| now_ms.saturating_sub(since) / 1000),
                detail,
                "account_recovered: the provider serves the account again; it is selectable"
            ),
            _ => tracing::info!(
                account = %ticket.account_id,
                outcome = outcome.as_str(),
                detail,
                "re-check of an account its organization refuses: the mark stands"
            ),
        }
        self.persist();
        transition
    }

    /// The re-checks recorded since the start, as (account id, outcome,
    /// count), for the `account_refusal_rechecks_total` counter.
    pub fn recheck_counts(&self) -> Vec<(String, RecheckOutcome, u64)> {
        self.inner
            .recheck_counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|((account_id, outcome), count)| (account_id.clone(), *outcome, *count))
            .collect()
    }

    /// Whether a second-channel check is installed.
    pub fn has_second_channel(&self) -> bool {
        self.inner.second_channel.get().is_some()
    }

    /// The record of `name` of `agent`, if it has one.
    pub fn record(&self, agent: AgentSoftware, name: &str) -> Option<AccountHealthRecord> {
        self.lock().record(&ah_account_limits::account_id(agent, name)).cloned()
    }

    /// A provider `401` answered to the credential of `name` of `agent`,
    /// whose body was `body` (only its error code is kept). Starts the
    /// episode's second-channel check when it opens one, and persists.
    pub fn record_auth_failure(
        &self,
        agent: AgentSoftware,
        name: &str,
        body: &[u8],
        settings: &HealthSettings,
    ) -> HealthTransition {
        let account_id = ah_account_limits::account_id(agent, name);
        let class = ah_credentials::account_health::auth_failure_class(body);
        let now_ms = health_now_ms();
        let transition = self.lock().record_auth_failure(&account_id, &class, now_ms, settings);
        match transition {
            HealthTransition::BecameSuspect => {
                tracing::info!(
                    account = %account_id,
                    class = %class,
                    "upstream answered 401; the account is suspect (not marked unhealthy unless \
                     401s persist or a second channel confirms)"
                );
                self.start_second_channel(&account_id, now_ms);
            }
            HealthTransition::BecameUnhealthy => tracing::warn!(
                account = %account_id,
                class = %class,
                "401s persisted past the window; the account is unhealthy and sessions move off it"
            ),
            _ => {}
        }
        self.persist();
        transition
    }

    /// The provider refused the credential of `name` of `agent` because the
    /// account's organization does not allow its subscription login
    /// ([`ah_credentials::account_health::is_organization_refusal`]): the
    /// account is unhealthy at once, until an operator verifies it again.
    /// Persists.
    pub fn record_organization_refusal(
        &self,
        agent: AgentSoftware,
        name: &str,
        settings: &HealthSettings,
    ) -> HealthTransition {
        let account_id = ah_account_limits::account_id(agent, name);
        let transition =
            self.lock().record_organization_refusal(&account_id, health_now_ms(), settings);
        if transition == HealthTransition::BecameUnhealthy {
            tracing::warn!(
                account = %account_id,
                "the provider says the account's organization does not allow its subscription \
                 login; the account is unhealthy and needs an operator, sessions move off it"
            );
        }
        self.persist();
        transition
    }

    /// A successful answer (status below 400) with the credential of `name`
    /// of `agent`: a suspect or unhealthy account recovers (not one its
    /// organization refused).
    pub fn record_success(&self, agent: AgentSoftware, name: &str) -> HealthTransition {
        let account_id = ah_account_limits::account_id(agent, name);
        let transition = self.lock().record_success(&account_id, health_now_ms());
        if transition.changed_record() {
            tracing::info!(account = %account_id, "the account answered successfully; healthy again");
            self.persist();
        }
        transition
    }

    /// The registry records a successful verification of `name` of `agent`
    /// at `verified_at` (`ah credentials verify`, a re-authentication): an
    /// episode that began before it ends.
    pub fn record_verified(
        &self,
        agent: AgentSoftware,
        name: &str,
        verified_at: chrono::DateTime<chrono::Utc>,
    ) -> HealthTransition {
        let account_id = ah_account_limits::account_id(agent, name);
        let transition = self.lock().record_verified(&account_id, verified_at.timestamp_millis());
        if transition.changed_record() {
            tracing::info!(account = %account_id, "the account was verified since its 401s; healthy again");
            self.persist();
        }
        transition
    }

    /// Record a finished second-channel check of the episode that began at
    /// `episode_started_at_ms`.
    pub fn record_second_channel(
        &self,
        account_id: &str,
        episode_started_at_ms: i64,
        result: SecondChannelResult,
    ) -> HealthTransition {
        let outcome = result.outcome;
        let transition =
            self.lock().record_second_channel(account_id, episode_started_at_ms, result);
        if transition == HealthTransition::BecameUnhealthy {
            tracing::warn!(
                account = %account_id,
                "the second channel confirmed the 401; the account is unhealthy"
            );
        } else {
            tracing::info!(
                account = %account_id,
                outcome = outcome.as_str(),
                "second-channel check of a suspect account finished"
            );
        }
        if transition.changed_record() {
            self.persist();
        }
        transition
    }

    /// The episode of `account_id` that began at `now_ms` gets one
    /// second-channel check, off the request path. Without a check
    /// installed, "unavailable" is the evidence at once.
    fn start_second_channel(&self, account_id: &str, now_ms: i64) {
        let Some(check) = self.inner.second_channel.get().cloned() else {
            self.lock().record_second_channel(
                account_id,
                now_ms,
                SecondChannelResult::unavailable(
                    now_ms,
                    "no account-page check is available on this proxy host",
                ),
            );
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let monitor = self.clone();
        let account_id = account_id.to_string();
        runtime.spawn(async move {
            let result = check.check(&account_id).await;
            monitor.record_second_channel(&account_id, now_ms, result);
        });
    }

    /// Write the book to the store's health file, off the caller's path. A
    /// failure is logged; the in-memory state still decides selection.
    fn persist(&self) {
        let Some(dir) = self.inner.store.get().cloned() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let monitor = self.clone();
        runtime.spawn(async move {
            let _turn = monitor.inner.write_turn.lock().await;
            let file = monitor.lock().to_file(health_now_ms());
            if let Err(error) = write_account_health(&dir, &file).await {
                tracing::warn!(
                    %error,
                    file = ACCOUNT_HEALTH_FILE,
                    "cannot write the account health file; `ah credentials status` shows stale \
                     health"
                );
            }
        });
    }

    /// Wait until every write started so far has finished (tests).
    #[cfg(test)]
    pub(crate) async fn flushed(&self) {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        let _turn = self.inner.write_turn.lock().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::account_health::{HealthState, SecondChannelOutcome, UnhealthyCause};

    /// A test double of Credential-Automation's account-page check: answers
    /// `outcome` and counts its calls.
    struct FakeAccountPage {
        outcome: SecondChannelOutcome,
        calls: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl SecondChannelCheck for FakeAccountPage {
        async fn check(&self, account_id: &str) -> SecondChannelResult {
            self.calls.lock().unwrap().push(account_id.to_string());
            SecondChannelResult {
                outcome: self.outcome,
                at_ms: health_now_ms(),
                method: "account_page".to_string(),
                detail: None,
            }
        }
    }

    const BODY: &[u8] = br#"{"type":"error","error":{"type":"authentication_error"}}"#;

    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_confirming_second_channel_marks_the_account_on_its_first_401() {
        let monitor = AccountHealthMonitor::default();
        let page = Arc::new(FakeAccountPage {
            outcome: SecondChannelOutcome::Confirmed,
            calls: Mutex::default(),
        });
        assert!(monitor.set_second_channel(page.clone()));
        let transition = monitor.record_auth_failure(
            AgentSoftware::Claude,
            "a",
            BODY,
            &HealthSettings::default(),
        );
        assert_eq!(transition, HealthTransition::BecameSuspect);
        settle().await;
        assert!(monitor.is_unhealthy(AgentSoftware::Claude, "a"));
        let record = monitor.record(AgentSoftware::Claude, "a").unwrap();
        assert_eq!(record.cause, Some(UnhealthyCause::SecondChannelConfirmed));
        assert_eq!(record.failure_class, "authentication_error");
        // One check per episode: a second 401 starts none.
        monitor.record_auth_failure(AgentSoftware::Claude, "a", BODY, &HealthSettings::default());
        settle().await;
        assert_eq!(page.calls.lock().unwrap().as_slice(), ["claude:a"]);
    }

    #[tokio::test]
    async fn a_denying_second_channel_keeps_the_account_suspect() {
        let monitor = AccountHealthMonitor::default();
        monitor.set_second_channel(Arc::new(FakeAccountPage {
            outcome: SecondChannelOutcome::Denied,
            calls: Mutex::default(),
        }));
        monitor.record_auth_failure(AgentSoftware::Codex, "b", BODY, &HealthSettings::default());
        settle().await;
        assert!(!monitor.is_unhealthy(AgentSoftware::Codex, "b"));
        let record = monitor.record(AgentSoftware::Codex, "b").unwrap();
        assert_eq!(record.state, HealthState::Suspect);
        assert_eq!(
            record.second_channel.map(|check| check.outcome),
            Some(SecondChannelOutcome::Denied)
        );
    }

    #[tokio::test]
    async fn without_a_check_unavailable_is_recorded_and_the_store_is_written_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = AccountHealthMonitor::default();
        assert!(monitor.attach_store(dir.path().to_path_buf()));
        monitor.record_auth_failure(AgentSoftware::Claude, "c", BODY, &HealthSettings::default());
        monitor.flushed().await;
        let record = monitor.record(AgentSoftware::Claude, "c").unwrap();
        let check = record.second_channel.expect("evidence recorded");
        assert_eq!(check.outcome, SecondChannelOutcome::Unavailable);
        assert_eq!(check.method, "none");
        let file = read_account_health(dir.path()).expect("the health file is written");
        assert_eq!(file.accounts.len(), 1);
        assert_eq!(file.accounts[0].account_id, "claude:c");

        // A success recovers and is persisted; a new monitor restores it.
        monitor.record_success(AgentSoftware::Claude, "c");
        monitor.flushed().await;
        let restarted = AccountHealthMonitor::default();
        restarted.attach_store(dir.path().to_path_buf());
        let restored = restarted.record(AgentSoftware::Claude, "c").unwrap();
        assert_eq!(restored.state, HealthState::Healthy);
        assert!(restored.recovered.is_some());
    }
}
