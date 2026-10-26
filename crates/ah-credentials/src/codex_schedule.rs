// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Refresh scheduler for stored Codex accounts (CXR M4).
//!
//! `specs/Codex-OAuth-Refresh.md` § Scheduling and CXR-AREQ4. A tick runs on the
//! daemon's sync interval. For each authorised Codex account it refreshes the token
//! when it is due, which is inside the 30-minute lead window (spec O4), at the 8-day
//! floor, or when forced. It never sends a token the server has rejected or that is
//! in doubt.
//!
//! The scheduler owns only the backoff of transient failures. Everything that must
//! survive a restart (`NeedsReauth`, `Suspect`) is in the custody record, which the
//! refresh already writes. Backoff itself is in memory: a restart clears it, and the
//! spec records that as a known gap.
//!
//! The six-hour bound of the entitlement contract (`D`, see `entitlement.rs`) is met
//! by ticking at least that often. [`validate_tick_interval`] refuses a longer tick.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::codex_account::{CodexRecordError, CodexRecordStore};
use crate::codex_oauth::{CodexOAuthError, TokenEndpoint};
use crate::codex_refresh::{CodexRefreshError, RefreshOutcome, RefreshPolicy, refresh_account};
use crate::entitlement::DETECTION_BOUND;

/// Default backoff base, doubled per consecutive transient failure.
pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(60);
/// Backoff ceiling.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// Consecutive transient failures before the account needs an operator.
pub const DEFAULT_MAX_TRANSIENT_FAILURES: u32 = 5;

/// What a tick may do to an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulePolicy {
    pub refresh: RefreshPolicy,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    pub max_transient_failures: u32,
}

impl Default for SchedulePolicy {
    fn default() -> Self {
        Self {
            refresh: RefreshPolicy::default(),
            base_backoff: DEFAULT_BASE_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            max_transient_failures: DEFAULT_MAX_TRANSIENT_FAILURES,
        }
    }
}

/// Backoff delay after `failures` consecutive transient failures (1-based): the base,
/// doubled per failure, capped at the ceiling.
pub fn backoff_delay(failures: u32, policy: &SchedulePolicy) -> Duration {
    let shift = failures.saturating_sub(1).min(20);
    let delay = policy.base_backoff.saturating_mul(1u32 << shift);
    delay.min(policy.max_backoff)
}

/// Refuses a tick interval longer than the detection bound, so a plan change is seen
/// within `D` (MAS-AREQ6 measure 2).
pub fn validate_tick_interval(tick: Duration) -> Result<(), ScheduleError> {
    let bound = DETECTION_BOUND.to_std().map_err(|_| ScheduleError::Bound)?;
    if tick > bound {
        return Err(ScheduleError::TickTooLong { tick, bound });
    }
    Ok(())
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ScheduleError {
    #[error("tick interval {tick:?} exceeds the detection bound {bound:?}")]
    TickTooLong { tick: Duration, bound: Duration },
    #[error("detection bound is not representable")]
    Bound,
}

/// Per-account backoff state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountBackoff {
    pub failures: u32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    /// Set when the account must not be attempted automatically any more.
    pub needs_attention: bool,
}

/// What one tick did for one account. Carries no token material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickEvent {
    /// Access token fresh; nothing sent.
    Fresh { account: String },
    /// A write-ahead record from an earlier crash was applied.
    RecoveredPending { account: String, generation: u64 },
    /// Tokens rotated and committed. `plan` and `plan_as_of` feed the entitlement gate.
    Refreshed {
        account: String,
        generation: u64,
        plan: Option<String>,
        plan_as_of: Option<DateTime<Utc>>,
    },
    /// The refresh token was rejected; the account needs an operator re-login.
    NeedsReauth { account: String, generation: u64 },
    /// The family is in doubt; nothing automatic will be sent.
    Suspect { account: String, generation: u64 },
    /// A transient failure; the next attempt is at `retry_at`.
    Retry {
        account: String,
        failures: u32,
        retry_at: DateTime<Utc>,
    },
    /// Automatic attempts stopped; the operator must act.
    NeedsAttention { account: String, reason: String },
    /// Not attempted this tick (not this host's account, or still backing off).
    Skipped { account: String, reason: String },
}

/// Drives refresh over a set of accounts, keeping per-account backoff between ticks.
#[derive(Debug, Default)]
pub struct CodexScheduler {
    policy: SchedulePolicy,
    backoff: HashMap<String, AccountBackoff>,
}

impl CodexScheduler {
    pub fn new(policy: SchedulePolicy) -> Self {
        Self {
            policy,
            backoff: HashMap::new(),
        }
    }

    /// The backoff state of an account, for status and tests.
    pub fn backoff_for(&self, account: &str) -> AccountBackoff {
        self.backoff.get(account).cloned().unwrap_or_default()
    }

    /// Runs one tick over `accounts`, in order, and returns what happened to each.
    pub async fn tick(
        &mut self,
        store: &CodexRecordStore,
        http: &reqwest::Client,
        endpoint: &TokenEndpoint,
        accounts: &[String],
        now: DateTime<Utc>,
    ) -> Vec<TickEvent> {
        let mut events = Vec::with_capacity(accounts.len());
        for account in accounts {
            let event = self.tick_one(store, http, endpoint, account, now).await;
            events.push(event);
        }
        events
    }

    async fn tick_one(
        &mut self,
        store: &CodexRecordStore,
        http: &reqwest::Client,
        endpoint: &TokenEndpoint,
        account: &str,
        now: DateTime<Utc>,
    ) -> TickEvent {
        let state = self.backoff.entry(account.to_string()).or_default().clone();
        if state.needs_attention {
            return TickEvent::Skipped {
                account: account.to_string(),
                reason: "needs operator attention".to_string(),
            };
        }
        if let Some(until) = state.next_attempt_at {
            if until > now {
                return TickEvent::Skipped {
                    account: account.to_string(),
                    reason: format!("backing off until {}", until.to_rfc3339()),
                };
            }
        }

        let result = refresh_account(
            store,
            http,
            endpoint,
            account,
            now,
            self.policy.refresh,
            false,
        )
        .await;
        match result {
            Ok(outcome) => self.on_outcome(store, account, outcome),
            Err(error) => self.on_error(account, error, now),
        }
    }

    fn on_outcome(
        &mut self,
        store: &CodexRecordStore,
        account: &str,
        outcome: RefreshOutcome,
    ) -> TickEvent {
        self.backoff.insert(account.to_string(), AccountBackoff::default());
        match outcome {
            RefreshOutcome::Fresh { .. } => TickEvent::Fresh {
                account: account.to_string(),
            },
            RefreshOutcome::RecoveredPending { generation } => TickEvent::RecoveredPending {
                account: account.to_string(),
                generation,
            },
            RefreshOutcome::Refreshed { generation } => {
                // The committed record carries the plan read from the fresh id token.
                let (plan, plan_as_of) = match store.load(account) {
                    Ok(Some(record)) => (record.plan, record.entitlement_checked_at),
                    _ => (None, None),
                };
                TickEvent::Refreshed {
                    account: account.to_string(),
                    generation,
                    plan,
                    plan_as_of,
                }
            }
            RefreshOutcome::NeedsReauth { generation } => {
                self.stop(account);
                TickEvent::NeedsReauth {
                    account: account.to_string(),
                    generation,
                }
            }
            RefreshOutcome::Suspect { generation } => {
                self.stop(account);
                TickEvent::Suspect {
                    account: account.to_string(),
                    generation,
                }
            }
        }
    }

    fn on_error(
        &mut self,
        account: &str,
        error: CodexRefreshError,
        now: DateTime<Utc>,
    ) -> TickEvent {
        match error {
            // This host is not the refresher: nothing to back off, nothing to report as
            // a failure. The refresher host does this account's refresh.
            CodexRefreshError::Store(CodexRecordError::NotAuthorisedRefresher { .. }) => {
                TickEvent::Skipped {
                    account: account.to_string(),
                    reason: "this host is not the authorised refresher".to_string(),
                }
            }
            CodexRefreshError::Transient(_) => {
                let entry = self.backoff.entry(account.to_string()).or_default();
                entry.failures += 1;
                let failures = entry.failures;
                if failures >= self.policy.max_transient_failures {
                    self.stop(account);
                    return TickEvent::NeedsAttention {
                        account: account.to_string(),
                        reason: format!("{failures} consecutive transient failures"),
                    };
                }
                let retry_at = now
                    + chrono::Duration::from_std(backoff_delay(failures, &self.policy))
                        .unwrap_or_else(|_| chrono::Duration::minutes(30));
                self.backoff.get_mut(account).expect("entry exists").next_attempt_at =
                    Some(retry_at);
                TickEvent::Retry {
                    account: account.to_string(),
                    failures,
                    retry_at,
                }
            }
            // Anything else is not a transient condition: stop and tell the operator.
            CodexRefreshError::OAuth(e) => {
                self.stop(account);
                TickEvent::NeedsAttention {
                    account: account.to_string(),
                    reason: describe(&e),
                }
            }
            CodexRefreshError::Store(e) => {
                self.stop(account);
                TickEvent::NeedsAttention {
                    account: account.to_string(),
                    reason: format!("custody record: {e}"),
                }
            }
        }
    }

    fn stop(&mut self, account: &str) {
        let entry = self.backoff.entry(account.to_string()).or_default();
        entry.needs_attention = true;
        entry.next_attempt_at = None;
    }

    /// Clears an account's attention flag and backoff after an operator has acted.
    pub fn clear(&mut self, account: &str) {
        self.backoff.remove(account);
    }
}

fn describe(error: &CodexOAuthError) -> String {
    match error {
        CodexOAuthError::AccountMismatch { .. } => "id token account mismatch".to_string(),
        CodexOAuthError::InvalidResponse(what) => format!("invalid token response: {what}"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        let p = SchedulePolicy::default();
        assert_eq!(backoff_delay(1, &p), Duration::from_secs(60));
        assert_eq!(backoff_delay(2, &p), Duration::from_secs(120));
        assert_eq!(backoff_delay(3, &p), Duration::from_secs(240));
        assert_eq!(backoff_delay(30, &p), p.max_backoff);
    }

    #[test]
    fn a_tick_longer_than_the_detection_bound_is_refused() {
        assert!(validate_tick_interval(Duration::from_secs(5 * 60)).is_ok());
        assert!(validate_tick_interval(Duration::from_secs(6 * 3600)).is_ok());
        assert!(matches!(
            validate_tick_interval(Duration::from_secs(7 * 3600)),
            Err(ScheduleError::TickTooLong { .. })
        ));
    }

    #[test]
    fn the_lead_window_is_thirty_minutes() {
        assert_eq!(RefreshPolicy::default().lead, chrono::Duration::minutes(30));
    }
}
