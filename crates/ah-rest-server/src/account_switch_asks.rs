// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's queue of operator account switches
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated
//! switch; `specs/REST-Service/API.md` § Switch Session Account; milestone M7
//! of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! In remote mode only the proxy host holds the session's capture session and
//! the credential it presents, and it holds no inbound channel from the hub.
//! A `POST /api/v1/sessions/{id}/account-switch` therefore becomes a switch
//! the hub **queues** ([`AccountSwitchBroker::ask`]) for the proxy that serves
//! the session; the proxy **polls** for them with its service token
//! ([`AccountSwitchBroker::poll`], `GET /api/v1/llm-proxy/switch-requests`),
//! performs the switch where the binding is and **answers**
//! ([`AccountSwitchBroker::answer`], `POST
//! /api/v1/llm-proxy/switch-requests/{id}`); the hub hands the answer to the
//! waiting caller. It is the carrier of the context breakdown
//! ([`crate::context_asks`]) for another ask, with the same authentication
//! and the same bounds.
//!
//! **Nothing is kept.** A switch and its answer live in memory only until the
//! answer is delivered or the 60-second deadline passes (the switch itself is
//! recorded by the handler as the session event `SessionAccountSwitched`).
//!
//! **Bounds.** At most one switch is outstanding per session (a second is
//! `429`: two switches of one session must not race), at most
//! [`SWITCHES_PER_OWNER_MAX`] per owner and [`SWITCHES_PER_ORG_MAX`] per
//! organization. A switch is handed to exactly one poller, and is never
//! performed twice: a switch whose deadline passed is dropped, not retried.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_rest_api_contract::{
    AccountSwitchRefusalReason, LLM_PROXY_SWITCH_REQUESTS_MAX, LlmProxySwitchAnswer,
    LlmProxySwitchRequest, LlmProxySwitched,
};
use tokio::sync::{Notify, oneshot};

/// How long the hub waits for a proxy's answer.
pub const SWITCH_TIMEOUT: Duration = Duration::from_secs(60);
/// A proxy that polled within this long ago is polling.
pub const SWITCH_POLLER_FRESH: Duration = Duration::from_secs(45);
/// The most switches one owner may have outstanding.
pub const SWITCHES_PER_OWNER_MAX: usize = 4;
/// The most switches one organization may have outstanding.
pub const SWITCHES_PER_ORG_MAX: usize = 256;

/// Why a switch did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchFailure {
    /// No proxy of the session's organization is polling (`503`).
    Unreachable,
    /// No answer in [`SWITCH_TIMEOUT`] (`504`).
    Timeout,
    /// Another switch of the session is outstanding, or a limit (`429`).
    TooManyRequests,
    /// The proxy refused the switch (`409`).
    Refused(AccountSwitchRefusalReason),
    /// The proxy host serves no such strategy (`400`); the names it serves.
    UnknownStrategy(Vec<String>),
    /// The proxy holds no such open capture session (`503`: the session is not
    /// one it can switch now).
    SessionUnknown,
    /// The proxy failed, or its answer did not validate (`502`).
    HolderError,
}

/// A switch to queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchAsk {
    /// The organization whose proxy holds the session's capture session.
    pub org_id: String,
    /// The Agent Harbor session.
    pub ah_session_id: String,
    /// The capture session the proxy holds the binding under.
    pub capture_session_id: String,
    /// The caller, for the per-owner limit.
    pub owner_key: String,
    /// The account to move to; `None` for an automatic choice.
    pub target_account: Option<String>,
    /// The canonical strategy name of an automatic choice.
    pub strategy: Option<String>,
}

/// What a switch resolves to.
pub type SwitchOutcome = Result<LlmProxySwitched, SwitchFailure>;

struct Pending {
    ask: SwitchAsk,
    deadline: Instant,
    deadline_ms: u64,
    /// Handed to a poller.
    handed: bool,
    waiter: Option<oneshot::Sender<SwitchOutcome>>,
}

#[derive(Default)]
struct Inner {
    pending: HashMap<String, Pending>,
    /// `(org, session)` to the id of its outstanding switch.
    by_session: HashMap<(String, String), String>,
    last_poll: HashMap<String, Instant>,
    notifiers: HashMap<String, Arc<Notify>>,
    next_id: u64,
}

/// The queue. See the module documentation.
#[derive(Default)]
pub struct AccountSwitchBroker {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for AccountSwitchBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSwitchBroker").finish_non_exhaustive()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl AccountSwitchBroker {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether a proxy of `org_id` is polling (it polled within
    /// [`SWITCH_POLLER_FRESH`]).
    pub fn proxy_polling(&self, org_id: &str) -> bool {
        self.lock()
            .last_poll
            .get(org_id)
            .is_some_and(|at| at.elapsed() < SWITCH_POLLER_FRESH)
    }

    /// How many switches are outstanding (for tests).
    pub fn outstanding(&self) -> usize {
        self.lock().pending.len()
    }

    /// Queue the switch and wait for the proxy's answer.
    pub async fn ask(&self, ask: SwitchAsk) -> SwitchOutcome {
        // The lock is never held across an await: the block ends with the
        // channel to wait on.
        let (receiver, id, deadline) = {
            let mut inner = self.lock();
            if inner
                .last_poll
                .get(&ask.org_id)
                .is_none_or(|at| at.elapsed() >= SWITCH_POLLER_FRESH)
            {
                return Err(SwitchFailure::Unreachable);
            }
            let session_key = (ask.org_id.clone(), ask.ah_session_id.clone());
            if inner.by_session.contains_key(&session_key) {
                return Err(SwitchFailure::TooManyRequests);
            }
            let owner_asks = inner
                .pending
                .values()
                .filter(|p| p.ask.org_id == ask.org_id && p.ask.owner_key == ask.owner_key)
                .count();
            let org_asks = inner.pending.values().filter(|p| p.ask.org_id == ask.org_id).count();
            if owner_asks >= SWITCHES_PER_OWNER_MAX || org_asks >= SWITCHES_PER_ORG_MAX {
                return Err(SwitchFailure::TooManyRequests);
            }
            inner.next_id += 1;
            // Unguessable: a proxy of another organization must not be able to
            // answer it by guessing (and it is checked against the
            // organization anyway).
            let id = format!("sw-{}-{}", uuid::Uuid::new_v4().simple(), inner.next_id);
            let (sender, receiver) = oneshot::channel();
            let deadline = Instant::now() + SWITCH_TIMEOUT;
            let org_id = ask.org_id.clone();
            inner.pending.insert(
                id.clone(),
                Pending {
                    ask,
                    deadline,
                    deadline_ms: now_ms()
                        + u64::try_from(SWITCH_TIMEOUT.as_millis()).unwrap_or(60_000),
                    handed: false,
                    waiter: Some(sender),
                },
            );
            inner.by_session.insert(session_key, id.clone());
            let notifier = Arc::clone(inner.notifiers.entry(org_id).or_default());
            notifier.notify_waiters();
            // A poller that is between polls finds it on its next one.
            notifier.notify_one();
            (receiver, id, deadline)
        };
        // Whatever ends this wait, an answer, the deadline or the caller
        // going away (the handler's future is dropped when its client
        // disconnects), the switch leaves the queue: otherwise an abandoned
        // switch would hold its session's one slot and its owner's share of
        // the bounds for good.
        let _leave_the_queue = RemoveOnDrop { broker: self, id };
        match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), receiver).await {
            Ok(Ok(outcome)) => outcome,
            // The sender was dropped: the switch was removed unanswered.
            Ok(Err(_)) => Err(SwitchFailure::HolderError),
            // The deadline passed: the switch is gone and no answer is
            // accepted any more (a proxy that performs it late is told `404`
            // and nothing is recorded).
            Err(_) => Err(SwitchFailure::Timeout),
        }
    }

    fn remove(&self, id: &str) -> Option<Pending> {
        let mut inner = self.lock();
        let pending = inner.pending.remove(id)?;
        inner.by_session.remove(&(
            pending.ask.org_id.clone(),
            pending.ask.ah_session_id.clone(),
        ));
        Some(pending)
    }

    /// Hand out the switches of `org_id` waiting for a proxy (at most
    /// [`LLM_PROXY_SWITCH_REQUESTS_MAX`]), each to this poller only.
    fn take_ready(&self, org_id: &str) -> Vec<LlmProxySwitchRequest> {
        let mut inner = self.lock();
        inner.last_poll.insert(org_id.to_string(), Instant::now());
        let now = Instant::now();
        let mut ready: Vec<(&String, &mut Pending)> = inner
            .pending
            .iter_mut()
            .filter(|(_, p)| p.ask.org_id == org_id && !p.handed && p.deadline > now)
            .collect();
        ready.sort_by_key(|(_, p)| p.deadline);
        ready
            .into_iter()
            .take(LLM_PROXY_SWITCH_REQUESTS_MAX)
            .map(|(id, pending)| {
                pending.handed = true;
                LlmProxySwitchRequest {
                    id: id.clone(),
                    ah_session_id: pending.ask.ah_session_id.clone(),
                    capture_session_id: pending.ask.capture_session_id.clone(),
                    target_account: pending.ask.target_account.clone(),
                    strategy: pending.ask.strategy.clone(),
                    deadline_ms: pending.deadline_ms,
                }
            })
            .collect()
    }

    /// The switches of `org_id` waiting for a proxy, each handed to this
    /// poller only; empty when `wait` elapses with none. Records that the
    /// organization's proxy is polling.
    pub async fn poll(&self, org_id: &str, wait: Duration) -> Vec<LlmProxySwitchRequest> {
        let deadline = Instant::now() + wait;
        loop {
            let notifier = {
                let asks = self.take_ready(org_id);
                if !asks.is_empty() {
                    return asks;
                }
                Arc::clone(self.lock().notifiers.entry(org_id.to_string()).or_default())
            };
            let notified = notifier.notified();
            tokio::pin!(notified);
            // Register for the notification before re-checking, so a switch
            // queued between the check above and here is not missed.
            notified.as_mut().enable();
            let asks = self.take_ready(org_id);
            if !asks.is_empty() {
                return asks;
            }
            if Instant::now() >= deadline {
                return Vec::new();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = tokio::time::timeout(remaining, notified).await;
            if Instant::now() >= deadline {
                // One last look, then the empty answer.
                return self.take_ready(org_id);
            }
        }
    }

    /// Take a proxy's answer to switch `id`. `None` when the switch is
    /// unknown, expired, already answered, or another organization's (the
    /// route answers `404` for all four alike); otherwise the answer is
    /// checked and handed to the waiting caller.
    pub fn answer(&self, org_id: &str, id: &str, answer: LlmProxySwitchAnswer) -> Option<()> {
        {
            let inner = self.lock();
            let pending = inner.pending.get(id)?;
            if pending.ask.org_id != org_id || pending.deadline <= Instant::now() {
                return None;
            }
        }
        let mut pending = self.remove(id)?;
        let outcome = outcome_of_answer(&pending.ask, answer);
        if let Some(waiter) = pending.waiter.take() {
            let _ = waiter.send(outcome);
        }
        Some(())
    }
}

/// Removes a switch from the queue when its caller's wait ends for any reason,
/// including cancellation of the caller's future.
struct RemoveOnDrop<'a> {
    broker: &'a AccountSwitchBroker,
    id: String,
}

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        self.broker.remove(&self.id);
    }
}

/// Check a proxy's answer against the switch asked: a result names a
/// different account than the one left, and, for a named target, the target;
/// an error is one of the codes the proxy speaks. Anything else is a holder
/// error, never relayed.
pub fn outcome_of_answer(ask: &SwitchAsk, answer: LlmProxySwitchAnswer) -> SwitchOutcome {
    match (answer.result, answer.error) {
        (Some(result), None) => {
            let names_the_ask = result.account != result.previous_account
                && !result.account.is_empty()
                && ask.target_account.as_deref().is_none_or(|target| target == result.account);
            if names_the_ask {
                Ok(result)
            } else {
                Err(SwitchFailure::HolderError)
            }
        }
        (None, Some(error)) => Err(match error.code.as_str() {
            "pinned" => SwitchFailure::Refused(AccountSwitchRefusalReason::Pinned),
            "no_alternate" => SwitchFailure::Refused(AccountSwitchRefusalReason::NoAlternate),
            "target_not_permitted" => {
                SwitchFailure::Refused(AccountSwitchRefusalReason::TargetNotPermitted)
            }
            "unknown_strategy" => SwitchFailure::UnknownStrategy(error.strategies),
            "session_unknown" => SwitchFailure::SessionUnknown,
            _ => SwitchFailure::HolderError,
        }),
        // Both, or neither: not an answer.
        _ => Err(SwitchFailure::HolderError),
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests of the queue's bounds, hand-out and answer checks. No mock:
    //! the broker is driven directly with the contract's own types. The
    //! 60-second deadline is covered end to end by `tests/account_switch.rs`
    //! (the `503` path) since waiting it out here would only repeat the wait.

    use super::*;
    use ah_rest_api_contract::LlmProxySwitchError;

    fn ask(session: &str, owner: &str) -> SwitchAsk {
        SwitchAsk {
            org_id: "org".to_string(),
            ah_session_id: session.to_string(),
            capture_session_id: format!("cs-{session}"),
            owner_key: owner.to_string(),
            target_account: Some("b".to_string()),
            strategy: None,
        }
    }

    fn switched(previous: &str, account: &str) -> LlmProxySwitchAnswer {
        LlmProxySwitchAnswer {
            result: Some(LlmProxySwitched {
                previous_account: previous.to_string(),
                account: account.to_string(),
                provider: None,
            }),
            error: None,
        }
    }

    fn refused(code: &str) -> LlmProxySwitchAnswer {
        LlmProxySwitchAnswer {
            result: None,
            error: Some(LlmProxySwitchError {
                code: code.to_string(),
                strategies: vec!["balanced".to_string()],
            }),
        }
    }

    #[tokio::test]
    async fn without_a_polling_proxy_a_switch_is_unreachable_at_once() {
        let broker = AccountSwitchBroker::default();
        assert_eq!(
            broker.ask(ask("s", "u")).await,
            Err(SwitchFailure::Unreachable)
        );
        assert_eq!(broker.outstanding(), 0);
        // A poll of another organization does not count.
        broker.poll("other", Duration::ZERO).await;
        assert_eq!(
            broker.ask(ask("s", "u")).await,
            Err(SwitchFailure::Unreachable)
        );
    }

    #[tokio::test]
    async fn a_queued_switch_is_handed_to_one_poller_and_answered_once() {
        let broker = Arc::new(AccountSwitchBroker::default());
        broker.poll("org", Duration::ZERO).await;
        let asking = tokio::spawn({
            let broker = Arc::clone(&broker);
            async move { broker.ask(ask("s", "u")).await }
        });
        let handed = broker.poll("org", Duration::from_secs(5)).await;
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].ah_session_id, "s");
        assert_eq!(handed[0].capture_session_id, "cs-s");
        assert_eq!(handed[0].target_account.as_deref(), Some("b"));
        // Handed to exactly one poller.
        assert!(broker.poll("org", Duration::ZERO).await.is_empty());
        // Another organization's proxy cannot answer it.
        assert_eq!(
            broker.answer("other", &handed[0].id, switched("a", "b")),
            None
        );
        assert_eq!(
            broker.answer("org", &handed[0].id, switched("a", "b")),
            Some(())
        );
        assert_eq!(
            asking.await.expect("the ask"),
            Ok(LlmProxySwitched {
                previous_account: "a".into(),
                account: "b".into(),
                provider: None
            })
        );
        // Answered once.
        assert_eq!(
            broker.answer("org", &handed[0].id, switched("a", "b")),
            None
        );
        assert_eq!(broker.outstanding(), 0);
    }

    #[tokio::test]
    async fn a_caller_that_goes_away_leaves_no_switch_behind() {
        let broker = Arc::new(AccountSwitchBroker::default());
        broker.poll("org", Duration::ZERO).await;
        let asking = tokio::spawn({
            let broker = Arc::clone(&broker);
            async move { broker.ask(ask("s", "u")).await }
        });
        for _ in 0..200 {
            if broker.outstanding() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(broker.outstanding(), 1);
        // The handler's future is dropped when its client disconnects.
        asking.abort();
        let _ = asking.await;
        assert_eq!(broker.outstanding(), 0);
        // The session's slot is free again: this ask queues (and times out
        // only after the deadline), so it is raced against a short sleep.
        let again = tokio::time::timeout(Duration::from_millis(100), broker.ask(ask("s", "u")));
        assert!(again.await.is_err(), "the ask was queued, not refused");
    }

    #[tokio::test]
    async fn one_switch_per_session_and_four_per_owner() {
        let broker = Arc::new(AccountSwitchBroker::default());
        broker.poll("org", Duration::ZERO).await;
        let mut waiting = Vec::new();
        for session in ["s1", "s2", "s3", "s4"] {
            let broker = Arc::clone(&broker);
            waiting.push(tokio::spawn(
                async move { broker.ask(ask(session, "u")).await },
            ));
        }
        // Let the four register.
        for _ in 0..200 {
            if broker.outstanding() == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(broker.outstanding(), 4);
        // A second switch of one session, and a fifth of the owner, wait for
        // nothing: they are refused.
        assert_eq!(
            broker.ask(ask("s1", "u")).await,
            Err(SwitchFailure::TooManyRequests)
        );
        assert_eq!(
            broker.ask(ask("s5", "u")).await,
            Err(SwitchFailure::TooManyRequests)
        );
        let handed = broker.poll("org", Duration::ZERO).await;
        assert_eq!(handed.len(), 4);
        for ask in &handed {
            assert_eq!(broker.answer("org", &ask.id, refused("pinned")), Some(()));
        }
        for waiter in waiting {
            assert_eq!(
                waiter.await.expect("the ask"),
                Err(SwitchFailure::Refused(AccountSwitchRefusalReason::Pinned))
            );
        }
    }

    #[test]
    fn an_answer_is_checked_against_the_switch_asked() {
        let named = ask("s", "u");
        assert_eq!(
            outcome_of_answer(&named, switched("a", "b")).map(|s| s.account),
            Ok("b".to_string())
        );
        // The wrong account for a named target, no move, and an empty account
        // are the proxy's error, not an answer to relay.
        for wrong in [switched("a", "c"), switched("a", "a"), switched("a", "")] {
            assert_eq!(
                outcome_of_answer(&named, wrong),
                Err(SwitchFailure::HolderError)
            );
        }
        // An automatic choice may land on any other account.
        let automatic = SwitchAsk {
            target_account: None,
            strategy: Some("balanced".into()),
            ..named
        };
        assert_eq!(
            outcome_of_answer(&automatic, switched("a", "z")).map(|s| s.account),
            Ok("z".to_string())
        );
        for (code, expected) in [
            (
                "no_alternate",
                SwitchFailure::Refused(AccountSwitchRefusalReason::NoAlternate),
            ),
            (
                "target_not_permitted",
                SwitchFailure::Refused(AccountSwitchRefusalReason::TargetNotPermitted),
            ),
            (
                "unknown_strategy",
                SwitchFailure::UnknownStrategy(vec!["balanced".into()]),
            ),
            ("session_unknown", SwitchFailure::SessionUnknown),
            ("something else", SwitchFailure::HolderError),
        ] {
            assert_eq!(
                outcome_of_answer(&automatic, refused(code)),
                Err(expected),
                "{code}"
            );
        }
        // Both, or neither.
        let both = LlmProxySwitchAnswer {
            result: switched("a", "z").result,
            error: refused("pinned").error,
        };
        assert_eq!(
            outcome_of_answer(&automatic, both),
            Err(SwitchFailure::HolderError)
        );
        let neither = LlmProxySwitchAnswer {
            result: None,
            error: None,
        };
        assert_eq!(
            outcome_of_answer(&automatic, neither),
            Err(SwitchFailure::HolderError)
        );
    }
}
