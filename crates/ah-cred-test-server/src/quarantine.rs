// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Retry + quarantine for provider flakiness in the gated Tier-2 live suite.
//!
//! Real provider logins are occasionally flaky in ways that are NOT product
//! defects — transient 429/5xx, TLS resets, DNS hiccups, slow TOTP windows.
//! The gated M15 live tests (`e2e_live_unattended_relogin_all_providers`,
//! `e2e_live_session_migration_non_device_bound`) must not turn that provider
//! noise into red CI, but they also must **never** paper over a genuine
//! product failure. This module draws that line:
//!
//!   * [`FlakeClassifier`] decides whether an error string looks like transient
//!     provider flakiness (retryable) or a hard failure (must surface).
//!   * [`RetryPolicy`] computes a bounded exponential backoff schedule.
//!   * [`QuarantineLedger`] records per-account attempts and decides when an
//!     account has flaked past its retry budget and should be **quarantined** —
//!     reported as not-run, distinct from both success and hard failure.
//!   * [`run_with_retry_and_quarantine`] drives an async provider operation
//!     through the policy + ledger.
//!
//! The outcome taxonomy is deliberately three-valued — `Ok` / `Quarantined` /
//! `HardFailure` — so a caller can assert "at least one real recovery happened
//! AND nothing hard-failed" while tolerating a provider that was merely flaky.
//! A quarantined account is NEVER counted as a passing recovery.

use std::future::Future;
use std::time::Duration;

/// Classifies provider errors as transient (retryable) flakiness vs. hard
/// failures that must surface. The match is intentionally conservative: only
/// well-known transient signatures are treated as flaky; anything else is hard.
#[derive(Debug, Clone, Default)]
pub struct FlakeClassifier {
    /// Extra lowercase substrings that should also be treated as transient.
    extra_transient: Vec<String>,
}

/// Default lowercase substrings treated as transient provider flakiness.
pub const DEFAULT_TRANSIENT_SIGNATURES: &[&str] = &[
    "timeout",
    "timed out",
    "temporarily unavailable",
    "connection reset",
    "connection refused",
    "connection closed",
    "broken pipe",
    "eof",
    "dns",
    "name resolution",
    "tls",
    "handshake",
    "429",
    "too many requests",
    "rate limit",
    "500",
    "502",
    "503",
    "504",
    "bad gateway",
    "gateway timeout",
    "service unavailable",
    "server error",
];

impl FlakeClassifier {
    /// A classifier using only [`DEFAULT_TRANSIENT_SIGNATURES`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a provider-specific transient signature (matched case-insensitively).
    pub fn with_transient(mut self, signature: impl Into<String>) -> Self {
        self.extra_transient.push(signature.into().to_ascii_lowercase());
        self
    }

    /// True iff `error` looks like transient provider flakiness.
    pub fn is_transient(&self, error: &str) -> bool {
        let haystack = error.to_ascii_lowercase();
        DEFAULT_TRANSIENT_SIGNATURES.iter().any(|s| haystack.contains(s))
            || self.extra_transient.iter().any(|s| haystack.contains(s))
    }

    /// Classify an error string into a [`ProviderError`].
    pub fn classify(&self, error: impl Into<String>) -> ProviderError {
        let error = error.into();
        if self.is_transient(&error) {
            ProviderError::Flake(error)
        } else {
            ProviderError::Hard(error)
        }
    }
}

/// The result of a single provider attempt that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// Transient provider flakiness — the attempt may be retried.
    Flake(String),
    /// A hard failure that must surface (product defect / auth rejection).
    Hard(String),
}

impl ProviderError {
    /// The underlying message, regardless of class.
    pub fn message(&self) -> &str {
        match self {
            ProviderError::Flake(m) | ProviderError::Hard(m) => m,
        }
    }
}

/// Bounded exponential backoff schedule for retrying flaky provider ops.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Maximum number of attempts (>= 1). Attempt 1 is the first try.
    pub max_attempts: u32,
    /// Delay applied after the first failure.
    pub base_delay: Duration,
    /// Multiplier applied per additional consecutive failure.
    pub factor: u32,
    /// Cap on the computed delay.
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        // Three attempts with a gentle 2s→4s backoff suits nightly provider
        // flakiness without dragging a red run out indefinitely.
        Self {
            max_attempts: 3,
            base_delay: Duration::from_secs(2),
            factor: 2,
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    /// Backoff delay to wait *after* `attempt` (1-based) has failed, before the
    /// next attempt. `attempt == 0` yields `Duration::ZERO`.
    pub fn delay_after_attempt(&self, attempt: u32) -> Duration {
        if attempt == 0 {
            return Duration::ZERO;
        }
        let exp = attempt.saturating_sub(1);
        let mult = self.factor.max(1).checked_pow(exp).unwrap_or(u32::MAX);
        let scaled = self.base_delay.checked_mul(mult).unwrap_or(self.max_delay);
        scaled.min(self.max_delay)
    }
}

/// Per-account attempt bookkeeping across a live run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountQuarantine {
    pub account: String,
    /// Number of flaky attempts observed.
    pub flake_attempts: u32,
    /// The last transient reason that caused quarantine.
    pub last_reason: String,
}

/// Records which accounts flaked past their budget and were quarantined.
#[derive(Debug, Clone, Default)]
pub struct QuarantineLedger {
    quarantined: Vec<AccountQuarantine>,
}

impl QuarantineLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `account` exhausted its retry budget on transient flakiness.
    pub fn quarantine(
        &mut self,
        account: impl Into<String>,
        flake_attempts: u32,
        reason: impl Into<String>,
    ) {
        let account = account.into();
        // Keep a single entry per account (last reason wins).
        self.quarantined.retain(|q| q.account != account);
        self.quarantined.push(AccountQuarantine {
            account,
            flake_attempts,
            last_reason: reason.into(),
        });
    }

    /// True iff any account was quarantined.
    pub fn is_empty(&self) -> bool {
        self.quarantined.is_empty()
    }

    /// The quarantined accounts, in record order.
    pub fn entries(&self) -> &[AccountQuarantine] {
        &self.quarantined
    }

    /// Whether a specific account was quarantined.
    pub fn is_quarantined(&self, account: &str) -> bool {
        self.quarantined.iter().any(|q| q.account == account)
    }

    /// A human-readable, log-friendly summary naming each quarantined account.
    pub fn report(&self) -> String {
        if self.quarantined.is_empty() {
            return "no providers quarantined".to_string();
        }
        let items: Vec<String> = self
            .quarantined
            .iter()
            .map(|q| {
                format!(
                    "{} (after {} flaky attempts: {})",
                    q.account, q.flake_attempts, q.last_reason
                )
            })
            .collect();
        format!("QUARANTINED providers: [{}]", items.join("; "))
    }
}

/// The three-valued outcome of driving a provider operation with retry +
/// quarantine. A quarantined account is NEVER a success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryOutcome<T> {
    /// The operation succeeded (optionally after transient retries).
    Ok(T),
    /// Every attempt flaked transiently; the account was quarantined.
    Quarantined {
        flake_attempts: u32,
        last_reason: String,
    },
    /// A hard (non-transient) failure occurred and must surface.
    HardFailure(String),
}

impl<T> RetryOutcome<T> {
    pub fn is_ok(&self) -> bool {
        matches!(self, RetryOutcome::Ok(_))
    }
    pub fn is_quarantined(&self) -> bool {
        matches!(self, RetryOutcome::Quarantined { .. })
    }
    pub fn is_hard_failure(&self) -> bool {
        matches!(self, RetryOutcome::HardFailure(_))
    }
}

/// Drive an async provider operation for `account` through the retry policy and
/// quarantine ledger.
///
/// `op` receives the 1-based attempt number and returns `Ok(T)` on success or a
/// classified [`ProviderError`] on failure. Transient flakes are retried with
/// backoff up to `policy.max_attempts`; a hard failure stops immediately and is
/// returned. If the budget is exhausted on flakes only, the account is recorded
/// in `ledger` and [`RetryOutcome::Quarantined`] is returned.
pub async fn run_with_retry_and_quarantine<T, F, Fut>(
    account: &str,
    policy: &RetryPolicy,
    ledger: &mut QuarantineLedger,
    mut op: F,
) -> RetryOutcome<T>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
{
    let max = policy.max_attempts.max(1);
    let mut flake_attempts = 0u32;
    let mut last_reason = String::new();

    for attempt in 1..=max {
        match op(attempt).await {
            Ok(value) => return RetryOutcome::Ok(value),
            Err(ProviderError::Hard(msg)) => return RetryOutcome::HardFailure(msg),
            Err(ProviderError::Flake(msg)) => {
                flake_attempts += 1;
                last_reason = msg;
                if attempt < max {
                    let delay = policy.delay_after_attempt(attempt);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }
    }

    ledger.quarantine(account, flake_attempts, last_reason.clone());
    RetryOutcome::Quarantined {
        flake_attempts,
        last_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn classifier_flags_known_transient_signatures() {
        let c = FlakeClassifier::new();
        assert!(c.is_transient("HTTP 429 Too Many Requests"));
        assert!(c.is_transient("provider returned 503 Service Unavailable"));
        assert!(c.is_transient("connection reset by peer"));
        assert!(c.is_transient("TLS handshake timed out"));
        // A genuine auth rejection is NOT transient.
        assert!(!c.is_transient("invalid credentials: wrong TOTP code"));
        assert!(!c.is_transient("login succeeded but no token was captured"));
        assert!(matches!(
            c.classify("429 slow down"),
            ProviderError::Flake(_)
        ));
        assert!(matches!(
            c.classify("invalid credentials"),
            ProviderError::Hard(_)
        ));
    }

    #[test]
    fn classifier_honors_extra_transient() {
        let c = FlakeClassifier::new().with_transient("captcha interstitial");
        assert!(c.is_transient("hit a CAPTCHA interstitial"));
    }

    #[test]
    fn backoff_grows_and_caps() {
        let p = RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_secs(1),
            factor: 2,
            max_delay: Duration::from_secs(5),
        };
        assert_eq!(p.delay_after_attempt(0), Duration::ZERO);
        assert_eq!(p.delay_after_attempt(1), Duration::from_secs(1));
        assert_eq!(p.delay_after_attempt(2), Duration::from_secs(2));
        assert_eq!(p.delay_after_attempt(3), Duration::from_secs(4));
        // 8s would exceed the 5s cap.
        assert_eq!(p.delay_after_attempt(4), Duration::from_secs(5));
    }

    #[test]
    fn ledger_reports_and_dedups() {
        let mut l = QuarantineLedger::new();
        assert!(l.is_empty());
        assert_eq!(l.report(), "no providers quarantined");
        l.quarantine("grok", 3, "429");
        l.quarantine("grok", 4, "503"); // dedup: last wins
        assert_eq!(l.entries().len(), 1);
        assert_eq!(l.entries()[0].flake_attempts, 4);
        assert!(l.is_quarantined("grok"));
        assert!(l.report().contains("grok"));
    }

    fn zero_delay_policy(max_attempts: u32) -> RetryPolicy {
        RetryPolicy {
            max_attempts,
            base_delay: Duration::ZERO,
            factor: 2,
            max_delay: Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn retry_succeeds_after_transient_flakes() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut ledger = QuarantineLedger::new();
        let policy = zero_delay_policy(3);
        let calls2 = calls.clone();
        let outcome: RetryOutcome<&str> =
            run_with_retry_and_quarantine("codex", &policy, &mut ledger, move |attempt| {
                let calls = calls2.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if attempt < 2 {
                        Err(ProviderError::Flake("503 service unavailable".into()))
                    } else {
                        Ok("recovered")
                    }
                }
            })
            .await;
        assert_eq!(outcome, RetryOutcome::Ok("recovered"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(ledger.is_empty(), "a recovered account is not quarantined");
    }

    #[tokio::test]
    async fn exhausted_flakes_quarantine_not_pass() {
        let mut ledger = QuarantineLedger::new();
        let policy = zero_delay_policy(3);
        let outcome: RetryOutcome<()> =
            run_with_retry_and_quarantine("grok", &policy, &mut ledger, |_attempt| async {
                Err(ProviderError::Flake("429 too many requests".into()))
            })
            .await;
        assert!(outcome.is_quarantined());
        assert!(
            !outcome.is_ok(),
            "a quarantined account must never count as a pass"
        );
        assert!(ledger.is_quarantined("grok"));
        assert_eq!(ledger.entries()[0].flake_attempts, 3);
    }

    #[tokio::test]
    async fn hard_failure_surfaces_immediately() {
        let calls = Arc::new(AtomicU32::new(0));
        let mut ledger = QuarantineLedger::new();
        let policy = zero_delay_policy(5);
        let calls2 = calls.clone();
        let outcome: RetryOutcome<()> =
            run_with_retry_and_quarantine("claude", &policy, &mut ledger, move |_attempt| {
                let calls = calls2.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err(ProviderError::Hard(
                        "invalid credentials: wrong TOTP".into(),
                    ))
                }
            })
            .await;
        assert!(outcome.is_hard_failure());
        // A hard failure does not retry and does not quarantine.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(ledger.is_empty());
    }
}
