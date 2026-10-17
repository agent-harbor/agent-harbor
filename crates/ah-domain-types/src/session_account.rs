// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable session-to-account affinity (`RAR-AREQ6`).
//!
//! LLM providers partition price- and quota-determining prompt caches per
//! upstream account or organization
//! (`specs/3rd-Party-Agents/Prompt-Caching.md`), so a session that changes
//! account pays a cold cache write for its whole conversation prefix. Agent
//! Harbor therefore binds every session durably to the account it runs on and
//! preserves that binding across fork, crash restore and executor migration
//! (`specs/Credentials-Management.md` § Session-to-Account Affinity and
//! Persistence, `specs/Session-Lifecycle.md` § Resume / Continuation and
//! Account Affinity).
//!
//! This module is the single, crate-neutral vocabulary for that binding:
//!
//! - [`SessionAccountAffinity`] — the persisted state (the `sessions` row
//!   columns `associated_account`, `associated_provider`, `account_lineage`,
//!   `effective_allowed_providers`, `effective_allowed_accounts` and
//!   `history_exposed_repositories`);
//! - [`SessionAccountEvent`] — the account-bearing session lifecycle events
//!   (`SessionStarted`, `SessionResumed`, `SessionWaitingForRateLimitReset`,
//!   `SessionRateLimitWaitCompleted`, `SessionAccountSwitched`) in the form the
//!   REST contract, the ACP bridge, the durable `session_events` log and the
//!   `.ahr` stream all convert to and from;
//! - [`AccountLineageReplay`] — the deterministic fold that reconstructs a
//!   session's current account and its lineage from those events.

use serde::{Deserialize, Serialize};

/// Why a session became bound to an account (one [`AccountLineageEntry`]).
///
/// The wire spelling is the `snake_case` name, which is also the `reason` the
/// `SessionAccountSwitched` event carries for the switch reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountLineageReason {
    /// The session's first binding, chosen at launch.
    Initial,
    /// A fork (or seeded continuation) inherited its parent's account so its
    /// first turn hits the parent's warm prompt cache.
    ForkInherited,
    /// The automated credential switcher rotated away from a rate- or
    /// usage-limited account (`RAR5`).
    RateLimit,
    /// The automated credential switcher rotated away from an account whose
    /// credential failed authentication (`RAR5`).
    AuthFailure,
    /// A `Dormant` session resumed after its bound account was deleted,
    /// deactivated or is no longer permitted, so a permitted alternate was
    /// bound.
    ResumeAccountUnavailable,
    /// A `switch-os` migration authorized with `--allow-account-switch` bound a
    /// permitted alternate because the associated account could not be
    /// materialized on the target executor.
    ExecutorMigration,
}

impl AccountLineageReason {
    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::ForkInherited => "fork_inherited",
            Self::RateLimit => "rate_limit",
            Self::AuthFailure => "auth_failure",
            Self::ResumeAccountUnavailable => "resume_account_unavailable",
            Self::ExecutorMigration => "executor_migration",
        }
    }

    /// Parse the wire spelling; `None` for an unknown reason.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "initial" => Self::Initial,
            "fork_inherited" => Self::ForkInherited,
            "rate_limit" => Self::RateLimit,
            "auth_failure" => Self::AuthFailure,
            "resume_account_unavailable" => Self::ResumeAccountUnavailable,
            "executor_migration" => Self::ExecutorMigration,
            _ => return None,
        })
    }

    /// `true` for the reasons a `SessionAccountSwitched` event may carry (a
    /// change of account on a running or resuming session), `false` for the
    /// bindings that start a session's lineage.
    pub fn is_switch(self) -> bool {
        !matches!(self, Self::Initial | Self::ForkInherited)
    }
}

impl std::fmt::Display for AccountLineageReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One binding in a session's account lineage: the account the session ran on
/// from `at_ms` until the next entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountLineageEntry {
    /// The Agent Harbor credential account label (never a secret).
    pub account: String,
    /// The account's upstream provider (`anthropic`, `openai`, ...), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Why the session became bound to this account.
    pub reason: AccountLineageReason,
    /// When the binding took effect, Unix milliseconds.
    pub at_ms: u64,
}

/// A session's durable account binding and the repository LLM policy it runs
/// under (`RAR-AREQ3`, `RAR-AREQ6`).
///
/// `None` allow-lists mean "unrestricted"; an empty list would mean "nothing
/// permitted" and never occurs for an admitted session (admission fails closed
/// with `DisjointRepositoryLlmPolicy` instead).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccountAffinity {
    /// The account the session is currently bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_account: Option<String>,
    /// The bound account's upstream provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_provider: Option<String>,
    /// Every binding the session has had, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_lineage: Vec<AccountLineageEntry>,
    /// $\text{EffectiveProviders}(S)$ over $\text{GovernedRepos}(S)$, or `None`
    /// when no governed repository restricts providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_allowed_providers: Option<Vec<String>>,
    /// $\text{EffectiveAccounts}(S)$ over $\text{GovernedRepos}(S)$, or `None`
    /// when no governed repository restricts accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_allowed_accounts: Option<Vec<String>>,
    /// The cumulative set of repositories whose code has entered the session's
    /// transcript, i.e. $\text{GovernedRepos}(S)$ once the session has run. A
    /// fork, resume, `--seed-from` or `--btw` continuation inherits it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_exposed_repositories: Vec<String>,
}

impl SessionAccountAffinity {
    /// `true` when the session has no binding and no recorded policy at all
    /// (a session launched before `RAR4`, or one that uses no stored account).
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Whether the persisted policy permits `account` (an unqualified label or
    /// an `<agent>:<account>` token, matched on its account part) on
    /// `provider` (when given).
    pub fn permits(&self, account: &str, provider: Option<&str>) -> bool {
        let label = account_label(account);
        let account_ok = self.effective_allowed_accounts.as_ref().is_none_or(|allowed| {
            allowed.iter().any(|token| token == account || account_label(token) == label)
        });
        let provider_ok = match (provider, self.effective_allowed_providers.as_ref()) {
            (Some(provider), Some(allowed)) => {
                allowed.iter().any(|p| p.eq_ignore_ascii_case(provider))
            }
            _ => true,
        };
        account_ok && provider_ok
    }

    /// Record the session's first binding (`reason` is normally
    /// [`AccountLineageReason::Initial`] or
    /// [`AccountLineageReason::ForkInherited`]). A repeated binding to the
    /// account already bound is a no-op, so re-announcing a binding (a relaunch
    /// of the same session) never grows the lineage.
    pub fn bind(
        &mut self,
        account: impl Into<String>,
        provider: Option<String>,
        reason: AccountLineageReason,
        at_ms: u64,
    ) {
        let account = account.into();
        if self.associated_account.as_deref() == Some(account.as_str()) {
            if self.associated_provider.is_none() {
                self.associated_provider = provider;
            }
            return;
        }
        self.associated_account = Some(account.clone());
        self.associated_provider = provider.clone();
        self.account_lineage.push(AccountLineageEntry {
            account,
            provider,
            reason,
            at_ms,
        });
    }

    /// Record a switch to `to` (a no-op when `to` is already bound).
    pub fn switch_to(
        &mut self,
        to: impl Into<String>,
        provider: Option<String>,
        reason: AccountLineageReason,
        at_ms: u64,
    ) {
        self.bind(to, provider, reason, at_ms);
    }

    /// The affinity a fork, `--btw` or `--seed-from` child of this session
    /// starts with when its governed repositories are its parent's (a timeline
    /// branch, an in-place reconstruction in the parent's working directory):
    /// the parent's account, provider, policy and cumulative history exposure,
    /// with a lineage that starts at the inherited binding.
    ///
    /// When the child also adds repositories of its own, its policy must be
    /// resolved over $\text{RemainingRepos}(S_{\text{child}}) \cup
    /// \text{GovernedRepos}(S_{\text{parent}})$ instead
    /// (`ah_core::session_forker::resolve_fork_account_affinity`).
    pub fn inherited_by_fork(&self, at_ms: u64) -> Self {
        let mut child = Self {
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: self.effective_allowed_providers.clone(),
            effective_allowed_accounts: self.effective_allowed_accounts.clone(),
            history_exposed_repositories: self.history_exposed_repositories.clone(),
        };
        if let Some(account) = &self.associated_account {
            child.bind(
                account.clone(),
                self.associated_provider.clone(),
                AccountLineageReason::ForkInherited,
                at_ms,
            );
        }
        child
    }
}

/// The account part of an `<agent>:<account>` token (the whole token when it
/// is unqualified).
pub fn account_label(token: &str) -> &str {
    token.split_once(':').map_or(token, |(_, account)| account)
}

/// How a rate/usage-limit wait-out holds the session (`RAR5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitWaitMode {
    /// The proxy holds the in-flight request open until the reset.
    HoldInFlight,
    /// The session is parked `Dormant` with a scheduled resume at the reset.
    ParkDormant,
}

impl RateLimitWaitMode {
    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HoldInFlight => "hold_in_flight",
            Self::ParkDormant => "park_dormant",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "hold_in_flight" => Some(Self::HoldInFlight),
            "park_dormant" => Some(Self::ParkDormant),
            _ => None,
        }
    }
}

/// How a rate/usage-limit wait-out ended (`specs/Session-Lifecycle.md`
/// § Session Lifecycle Events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitWaitOutcome {
    /// The limit reset and the session continued on the same account.
    ResumedSameAccount,
    /// The wait was cancelled (the session was stopped while waiting).
    Cancelled,
    /// The retry after the reset failed and the switcher moved to a permitted
    /// alternate (a `SessionAccountSwitched` follows).
    SwitchedAfterRetryFailure,
}

impl RateLimitWaitOutcome {
    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ResumedSameAccount => "resumed_same_account",
            Self::Cancelled => "cancelled",
            Self::SwitchedAfterRetryFailure => "switched_after_retry_failure",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "resumed_same_account" => Some(Self::ResumedSameAccount),
            "cancelled" => Some(Self::Cancelled),
            "switched_after_retry_failure" => Some(Self::SwitchedAfterRetryFailure),
            _ => None,
        }
    }
}

/// The repository LLM policy a session started under, as recorded on
/// `SessionStarted` (allow-lists are `None` when unrestricted).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLlmPolicySummary {
    /// $\text{EffectiveProviders}(S)$, or `None` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// $\text{EffectiveAccounts}(S)$, or `None` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<Vec<String>>,
    /// $\text{GovernedRepos}(S)$, the history a continuation inherits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_exposed_repositories: Vec<String>,
}

impl SessionLlmPolicySummary {
    /// The policy part of a persisted affinity.
    pub fn of(affinity: &SessionAccountAffinity) -> Self {
        Self {
            allowed_providers: affinity.effective_allowed_providers.clone(),
            allowed_accounts: affinity.effective_allowed_accounts.clone(),
            history_exposed_repositories: affinity.history_exposed_repositories.clone(),
        }
    }
}

/// The account-bearing session lifecycle events, synchronized across the REST
/// contract (`ah_rest_api_contract::SessionEvent`), the ACP bridge, the durable
/// `session_events` log and the `.ahr` stream.
///
/// Account labels are Agent Harbor account names, never credential material,
/// so these events are safe to record and replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionAccountEvent {
    /// The session's first live process started bound to `account`.
    SessionStarted {
        /// The initially bound account (`None` for a session on ambient or
        /// custom-endpoint credentials).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// Its upstream provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// The repository LLM policy the session started under.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        policy: Option<SessionLlmPolicySummary>,
    },
    /// The session left `Dormant` and runs on `account` again.
    SessionResumed {
        /// The account the resumed process is bound to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// The switcher is waiting out a rate/usage limit on `account` (`RAR5`).
    SessionWaitingForRateLimitReset {
        /// The limited (and preserved) account.
        account: String,
        /// Its upstream provider, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// The exhausted window (`5h`, `7d`, ...), when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_window: Option<String>,
        /// The limit's reset time, Unix milliseconds.
        reset_at_ms: u64,
        /// The planned wait, seconds.
        wait_seconds: u64,
        /// Whether the turn is held in flight or the session is parked.
        mode: RateLimitWaitMode,
    },
    /// The wait-out finished (`RAR5`).
    SessionRateLimitWaitCompleted {
        /// The account the wait was on.
        account: String,
        /// How the wait ended.
        outcome: RateLimitWaitOutcome,
    },
    /// The session was rebound from `from_account` to `to_account`.
    SessionAccountSwitched {
        /// The previous account (`None` when the session had none recorded).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_account: Option<String>,
        /// The newly bound account.
        to_account: String,
        /// The new account's upstream provider, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// Why the switch happened.
        reason: AccountLineageReason,
    },
}

impl SessionAccountEvent {
    /// The event's type tag (`session_started`, `session_account_switched`,
    /// ...), shared by the REST contract's `type` field, the durable
    /// `session_events.kind` column and the ACP bridge's JSON `type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SessionStarted { .. } => "session_started",
            Self::SessionResumed { .. } => "session_resumed",
            Self::SessionWaitingForRateLimitReset { .. } => "session_waiting_for_rate_limit_reset",
            Self::SessionRateLimitWaitCompleted { .. } => "session_rate_limit_wait_completed",
            Self::SessionAccountSwitched { .. } => "session_account_switched",
        }
    }
}

/// The durable `session_events` form of a [`SessionAccountEvent`]: its row
/// `kind` and JSON payload.
pub type DurableAccountEvent = (String, String);

/// A decoded durable account event and its Unix-millisecond timestamp, or
/// `None` for a payload that carries no account information.
pub type DecodedAccountEvent = Option<(SessionAccountEvent, u64)>;

/// Encodes and decodes account-bearing lifecycle events in the durable
/// `session_events` form. The canonical codec is the REST contract's
/// (`ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC`): the log stores the
/// contract `SessionEvent` JSON that SSE consumers and the `.ahr` stream read.
/// Storage crates take a codec instead of depending on the contract crate.
#[derive(Debug, Clone, Copy)]
pub struct DurableAccountEventCodec {
    /// Encode an event that occurred at the given Unix-millisecond time.
    pub encode: fn(&SessionAccountEvent, u64) -> Result<DurableAccountEvent, serde_json::Error>,
    /// Decode a durable payload: `Ok(None)` for an event that carries no
    /// account information, otherwise the event and its timestamp.
    pub decode: fn(&str) -> Result<DecodedAccountEvent, serde_json::Error>,
}

/// An active wait-out, as reconstructed by [`AccountLineageReplay`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRateLimitWait {
    /// The account being waited on.
    pub account: String,
    /// The limit's reset time, Unix milliseconds.
    pub reset_at_ms: u64,
    /// Held in flight or parked.
    pub mode: RateLimitWaitMode,
}

/// The deterministic fold over [`SessionAccountEvent`]s that reconstructs a
/// session's current account, its lineage, its policy and any wait-out in
/// progress — from the durable `session_events` log or from an `.ahr`
/// recording alike.
///
/// Waiting out a limit never changes the account (that is its point, the
/// account's warm prompt cache is preserved), so only `SessionStarted`,
/// `SessionAccountSwitched` and a `SessionResumed` that names a different
/// account extend the lineage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountLineageReplay {
    affinity: SessionAccountAffinity,
    waiting: Option<ActiveRateLimitWait>,
}

impl AccountLineageReplay {
    /// An empty replay.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold `events` (each with its Unix-millisecond timestamp) in order.
    pub fn replay<'a>(events: impl IntoIterator<Item = (&'a SessionAccountEvent, u64)>) -> Self {
        let mut replay = Self::new();
        for (event, at_ms) in events {
            replay.apply(event, at_ms);
        }
        replay
    }

    /// Apply one event that occurred at `at_ms`.
    pub fn apply(&mut self, event: &SessionAccountEvent, at_ms: u64) {
        match event {
            SessionAccountEvent::SessionStarted {
                account,
                provider,
                policy,
            } => {
                if let Some(policy) = policy {
                    self.affinity.effective_allowed_providers = policy.allowed_providers.clone();
                    self.affinity.effective_allowed_accounts = policy.allowed_accounts.clone();
                    self.affinity.history_exposed_repositories =
                        policy.history_exposed_repositories.clone();
                }
                if let Some(account) = account {
                    self.affinity.bind(
                        account.clone(),
                        provider.clone(),
                        AccountLineageReason::Initial,
                        at_ms,
                    );
                }
            }
            SessionAccountEvent::SessionResumed { account } => {
                // A resume re-binds the persisted account; it is a lineage
                // change only when it is genuinely another account (which a
                // conforming producer announces with `SessionAccountSwitched`
                // first, making this a no-op).
                if let Some(account) = account {
                    self.affinity.switch_to(
                        account.clone(),
                        None,
                        AccountLineageReason::ResumeAccountUnavailable,
                        at_ms,
                    );
                }
                self.waiting = None;
            }
            SessionAccountEvent::SessionWaitingForRateLimitReset {
                account,
                reset_at_ms,
                mode,
                ..
            } => {
                self.waiting = Some(ActiveRateLimitWait {
                    account: account.clone(),
                    reset_at_ms: *reset_at_ms,
                    mode: *mode,
                });
            }
            SessionAccountEvent::SessionRateLimitWaitCompleted { .. } => {
                self.waiting = None;
            }
            SessionAccountEvent::SessionAccountSwitched {
                to_account,
                provider,
                reason,
                ..
            } => {
                self.affinity.switch_to(to_account.clone(), provider.clone(), *reason, at_ms);
                self.waiting = None;
            }
        }
    }

    /// The account the session is currently bound to.
    pub fn associated_account(&self) -> Option<&str> {
        self.affinity.associated_account.as_deref()
    }

    /// Every binding, oldest first.
    pub fn account_lineage(&self) -> &[AccountLineageEntry] {
        &self.affinity.account_lineage
    }

    /// The wait-out in progress, if any.
    pub fn active_wait(&self) -> Option<&ActiveRateLimitWait> {
        self.waiting.as_ref()
    }

    /// The reconstructed affinity.
    pub fn affinity(&self) -> &SessionAccountAffinity {
        &self.affinity
    }

    /// Consume the replay, yielding the reconstructed affinity.
    pub fn into_affinity(self) -> SessionAccountAffinity {
        self.affinity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_is_idempotent_and_switch_extends_lineage() {
        let mut affinity = SessionAccountAffinity::default();
        affinity.bind(
            "a",
            Some("anthropic".into()),
            AccountLineageReason::Initial,
            1,
        );
        affinity.bind("a", None, AccountLineageReason::Initial, 2);
        assert_eq!(affinity.account_lineage.len(), 1);
        affinity.switch_to("b", None, AccountLineageReason::RateLimit, 3);
        assert_eq!(affinity.associated_account.as_deref(), Some("b"));
        assert_eq!(affinity.account_lineage.len(), 2);
        assert_eq!(
            affinity.account_lineage[1].reason,
            AccountLineageReason::RateLimit
        );
    }

    #[test]
    fn permits_honours_qualified_tokens_and_providers() {
        let affinity = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["claude:corp".into()]),
            effective_allowed_providers: Some(vec!["anthropic".into()]),
            ..Default::default()
        };
        assert!(affinity.permits("corp", Some("anthropic")));
        assert!(affinity.permits("claude:corp", None));
        assert!(!affinity.permits("personal", None));
        assert!(!affinity.permits("corp", Some("openai")));
        assert!(SessionAccountAffinity::default().permits("anything", Some("xai")));
    }

    #[test]
    fn fork_inherits_account_policy_and_history() {
        let mut parent = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["corp".into()]),
            history_exposed_repositories: vec!["repo".into()],
            ..Default::default()
        };
        parent.bind("corp", None, AccountLineageReason::Initial, 1);
        parent.switch_to("corp-2", None, AccountLineageReason::RateLimit, 2);
        let child = parent.inherited_by_fork(5);
        assert_eq!(child.associated_account.as_deref(), Some("corp-2"));
        assert_eq!(child.history_exposed_repositories, vec!["repo".to_string()]);
        assert_eq!(child.account_lineage.len(), 1);
        assert_eq!(
            child.account_lineage[0].reason,
            AccountLineageReason::ForkInherited
        );
    }

    #[test]
    fn wire_spellings_round_trip() {
        for reason in [
            AccountLineageReason::Initial,
            AccountLineageReason::ForkInherited,
            AccountLineageReason::RateLimit,
            AccountLineageReason::AuthFailure,
            AccountLineageReason::ResumeAccountUnavailable,
            AccountLineageReason::ExecutorMigration,
        ] {
            assert_eq!(AccountLineageReason::parse(reason.as_str()), Some(reason));
            assert_eq!(
                serde_json::to_value(reason).unwrap(),
                serde_json::json!(reason.as_str())
            );
        }
    }
}
