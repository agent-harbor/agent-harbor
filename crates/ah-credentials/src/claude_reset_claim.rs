// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claiming Claude's banked resets (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! CLD-AREQ17 and § "Design: banked resets (CLD-M10, CLD-M11)";
//! `specs/Credentials-Management.md` § Banked reset credits; milestone
//! CLD-M11).
//!
//! # The gate (CLD-AREQ17, the operator's rule of 2026-12-10)
//!
//! [`claim_gate`] is one pure function. A claim is decided only when **all**
//! of these hold, checked in this order; the first that fails is the
//! recorded [`SkipReason`] and nothing is sent:
//!
//! 1. cloud work is queued ([`SkipReason::NoQueuedWork`]);
//! 2. the account can run cloud sessions now: its launch gate passes
//!    ([`SkipReason::CannotLaunch`]; "don't reset accounts before you have
//!    the ability to start sessions");
//! 3. the account's **weekly** window ([`WEEKLY_WINDOW`], `seven_day`) is
//!    at its limit ([`SkipReason::NotAtLimit`]; "you should not reset any
//!    account that's not on the limit"). Only the weekly window decides: a
//!    five-hour limit is never a reason to claim, since it clears by itself
//!    within five hours;
//! 4. the weekly window would not reset by itself within
//!    [`MIN_NATURAL_RESET_MS`] (4 hours; [`SkipReason::ResetsSoon`]: "don't
//!    reset accounts that are going to be reset anyway in 4 hours or less");
//! 5. a grant clears the weekly window and is usable now: resets left,
//!    `usable_now`, not paused, not past `ends_at`
//!    ([`SkipReason::NoUsableGrant`]). Of several, the one that expires
//!    first is claimed.
//!
//! # The claim (the `pool_claim` pattern)
//!
//! [`ResetClaimer::claim`] runs the gate, then:
//!
//! 1. **Reserve.** A row with a fresh `request_id` (a v4 UUID) is committed
//!    ([`ah_local_db::ResetClaimStore::reserve`]) **before anything is
//!    sent**. The database admits one `open` or `unknown` claim per account:
//!    a second claimant is refused ([`ClaimSkip::ClaimAlreadyOpen`]), and an
//!    account whose last claim has an unknown outcome is frozen
//!    ([`ClaimSkip::AccountFrozen`]) until the operator clears it
//!    ([`ResetClaimer::clear`]).
//! 2. **Send.** Through the [`ResetClaimTransport`], with the same id on
//!    every retry; the transport is the login's holder and sends under the
//!    held-login lock. A retry happens only after a send whose outcome is
//!    unknown; the provider answers a replayed id `already_used`.
//! 3. **Settle.** An answer is recorded with its `result`, `reason`,
//!    `resets_left` and `cleared`. A refusal (an HTTP 4xx) is recorded as
//!    `refused`: nothing was spent. When every send ends without an answer,
//!    or an answer carries a `result` the bundle does not know, the claim is
//!    `unknown` and the account is frozen.
//!
//! # Audit
//!
//! Every step is an audit event on the tracing target [`AUDIT_TARGET`]:
//! `reset_claim_skipped` (with its reason), `reset_claim_submitted`,
//! `reset_claim_outcome`, `reset_claim_unknown`, `reset_claim_frozen` and
//! `reset_claim_cleared`, with the account, the grant's kind and expiry, the
//! trigger, the queue depth, the window and its natural reset. The
//! request id appears as its first 8 characters only; no token, body or
//! provider text is logged. The durable record is the claim log itself
//! (`claude_reset_claims`), which `ah cloud resets log` prints.

use std::future::Future;
use std::time::Duration;

use ah_account_limits::ClaudeResetGrant;
use ah_local_db::{
    AnyPool, NewResetClaim, ResetClaimAnswer, ResetClaimRow, ResetClaimStore, ResetClaimTrigger,
    ResetReserveOutcome,
};

/// The tracing target of the claim's audit events.
pub const AUDIT_TARGET: &str = "ah_audit::claude_reset_claim";
/// A limited window that resets by itself within this long is waited out,
/// never claimed (the operator, 2026-12-10 01:35): 4 hours.
pub const MIN_NATURAL_RESET_MS: i64 = 4 * 3_600_000;
/// A window is at its limit when its status is `rejected` or its
/// utilization is at least this share (the live claim script's 99 %).
pub const AT_LIMIT_UTILIZATION: f64 = 0.99;
/// The window a claim is decided by: the weekly one (the operator,
/// 2026-12-10).
pub const WEEKLY_WINDOW: &str = "seven_day";
/// How many times one claim's request is sent at most.
pub const DEFAULT_SEND_ATTEMPTS: u32 = 3;
/// The pause between two sends of one claim.
pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(5);
/// The provider `result` values (Claude Code 2.1.322).
pub const KNOWN_RESULTS: [&str; 6] = [
    "reset",
    "already_used",
    "not_limited",
    "cooldown",
    "ineligible",
    "unavailable",
];

/// One window of the account as the gate sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitWindowState {
    /// The window's name as a grant's `clears` names it (`five_hour`,
    /// `seven_day`).
    pub name: String,
    /// The used share, 0 to 1.
    pub utilization: f64,
    /// Its status is `rejected`.
    pub rejected: bool,
    /// When it resets by itself, Unix milliseconds.
    pub resets_at_ms: Option<i64>,
}

impl LimitWindowState {
    /// Whether the window is at its limit.
    pub fn at_limit(&self) -> bool {
        self.rejected || self.utilization >= AT_LIMIT_UTILIZATION
    }
}

/// What the gate decides from.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimContext {
    /// The cloud work queued now (sessions waiting to launch).
    pub queued_work: u32,
    /// The account's launch gate passes (a fresh passing preflight).
    pub can_launch: bool,
    /// The account's windows, from a reading made for this decision.
    pub windows: Vec<LimitWindowState>,
    /// The account's grants, from the same reading.
    pub grants: Vec<ClaudeResetGrant>,
    /// Now, Unix milliseconds.
    pub now_ms: i64,
}

/// Why the gate decided not to claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// No cloud work is queued.
    NoQueuedWork,
    /// The account cannot run cloud sessions now.
    CannotLaunch,
    /// No window of the account is at its limit.
    NotAtLimit,
    /// Every window at its limit resets by itself within 4 hours.
    ResetsSoon,
    /// No grant usable now clears a window at its limit.
    NoUsableGrant,
}

impl SkipReason {
    /// The stable code.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoQueuedWork => "no_queued_work",
            Self::CannotLaunch => "cannot_launch",
            Self::NotAtLimit => "not_at_limit",
            Self::ResetsSoon => "resets_soon",
            Self::NoUsableGrant => "no_usable_grant",
        }
    }
}

/// The gate's choice: which grant to claim for which window.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimChoice {
    /// The grant to claim.
    pub grant: ClaudeResetGrant,
    /// The window at its limit that it clears.
    pub limited_window: String,
    /// When that window would reset by itself.
    pub natural_reset_at_ms: Option<i64>,
}

/// The gate (module documentation).
pub fn claim_gate(context: &ClaimContext) -> Result<ClaimChoice, SkipReason> {
    if context.queued_work == 0 {
        return Err(SkipReason::NoQueuedWork);
    }
    if !context.can_launch {
        return Err(SkipReason::CannotLaunch);
    }
    // Only the weekly window decides; a five-hour limit clears by itself.
    let Some(weekly) = context.windows.iter().find(|window| window.name == WEEKLY_WINDOW) else {
        return Err(SkipReason::NotAtLimit);
    };
    if !weekly.at_limit() {
        return Err(SkipReason::NotAtLimit);
    }
    // A weekly window with no stated reset is not known to reset soon.
    if weekly
        .resets_at_ms
        .is_some_and(|reset| reset - context.now_ms <= MIN_NATURAL_RESET_MS)
    {
        return Err(SkipReason::ResetsSoon);
    }
    let mut best: Option<(&ClaudeResetGrant, &LimitWindowState)> = None;
    for grant in context.grants.iter().filter(|grant| grant.claimable_at(context.now_ms)) {
        if !grant.clears.contains(&WEEKLY_WINDOW) {
            continue;
        }
        let expires = |g: &ClaudeResetGrant| g.ends_at_ms.unwrap_or(i64::MAX);
        if best.is_none_or(|(current, _)| expires(grant) < expires(current)) {
            best = Some((grant, weekly));
        }
    }
    let (grant, window) = best.ok_or(SkipReason::NoUsableGrant)?;
    Ok(ClaimChoice {
        grant: grant.clone(),
        limited_window: window.name.clone(),
        natural_reset_at_ms: window.resets_at_ms,
    })
}

/// What one send of a claim came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimSendOutcome {
    /// The provider answered.
    Answered {
        /// `result`.
        result: String,
        /// `reason`.
        reason: Option<String>,
        /// `resets_left`.
        resets_left: Option<u32>,
        /// `cleared`.
        cleared: Vec<String>,
    },
    /// The provider refused the request: nothing was spent.
    Refused {
        /// The HTTP status (0 when it was not sent at all).
        status: u16,
        /// Why, token-free.
        message: String,
    },
    /// No answer says what happened: the reset may have been spent.
    Unknown {
        /// What happened, token-free.
        detail: String,
    },
}

/// One send of a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetClaimSend {
    /// The account label.
    pub account: String,
    /// The grant.
    pub grant_id: String,
    /// The claim's one id, the same on every retry.
    pub request_id: String,
}

/// The request path of a claim: the account's login holder, which sends
/// `POST …/reset_rate_limits` under the held-login lock. Implementations
/// send exactly once per call and never mint an id.
pub trait ResetClaimTransport: Send + Sync {
    /// Send `request` once.
    fn send(&self, request: &ResetClaimSend) -> impl Future<Output = ClaimSendOutcome> + Send;
}

impl<T: ResetClaimTransport> ResetClaimTransport for std::sync::Arc<T> {
    fn send(&self, request: &ResetClaimSend) -> impl Future<Output = ClaimSendOutcome> + Send {
        T::send(self, request)
    }
}

/// Why a claim was not made, or did not settle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimSkip {
    /// The gate said no.
    Gate(SkipReason),
    /// Another claim of the account is open.
    ClaimAlreadyOpen {
        /// Its id.
        request_id: String,
    },
    /// An earlier claim of the account has an unknown outcome: nothing was
    /// sent.
    AccountFrozen {
        /// Its id.
        request_id: String,
    },
    /// This claim was sent and no answer says whether a reset was spent; the
    /// account is frozen from now on.
    OutcomeUnknown {
        /// Its id.
        request_id: String,
    },
    /// The claim was cleared while in flight.
    Superseded,
}

impl ClaimSkip {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Gate(reason) => reason.code(),
            Self::ClaimAlreadyOpen { .. } => "claim_already_open",
            Self::AccountFrozen { .. } => "account_frozen",
            Self::OutcomeUnknown { .. } => "claim_outcome_unknown",
            Self::Superseded => "claim_superseded",
        }
    }
}

/// A claim that was not made, or whose store failed.
#[derive(Debug, thiserror::Error)]
pub enum ResetClaimError {
    /// Not claimed (or not settled) for this reason.
    #[error("reset claim skipped: {}", .0.code())]
    Skipped(ClaimSkip),
    /// The claim log failed.
    #[error("reset claim log: {0}")]
    Store(#[from] ah_local_db::Error),
}

/// What a claim request asks for.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimInput {
    /// The account label.
    pub account: String,
    /// What decided it.
    pub trigger: ResetClaimTrigger,
    /// What the gate decides from.
    pub context: ClaimContext,
}

/// The claimer of one organization on one host (module documentation).
pub struct ResetClaimer<T> {
    pool: AnyPool,
    org_id: String,
    host: String,
    transport: T,
    send_attempts: u32,
    retry_delay: Duration,
}

impl<T: ResetClaimTransport> ResetClaimer<T> {
    /// A claimer over the claim log in `pool`, sending from `host`.
    pub fn new(pool: AnyPool, org_id: &str, host: &str, transport: T) -> Self {
        Self {
            pool,
            org_id: org_id.to_owned(),
            host: host.to_owned(),
            transport,
            send_attempts: DEFAULT_SEND_ATTEMPTS,
            retry_delay: DEFAULT_RETRY_DELAY,
        }
    }

    /// Send each claim at most `attempts` times (at least once), `delay`
    /// apart.
    pub fn with_retries(mut self, attempts: u32, delay: Duration) -> Self {
        self.send_attempts = attempts.max(1);
        self.retry_delay = delay;
        self
    }

    fn store(&self) -> ResetClaimStore<'_> {
        ResetClaimStore::new(&self.pool)
    }

    /// Decide and, when the gate passes, make one claim (module
    /// documentation). Answers the settled row (also for a refusal or an
    /// answer such as `not_limited`: the provider's `result` says what
    /// happened); an unknown outcome is [`ClaimSkip::OutcomeUnknown`].
    pub async fn claim(&self, input: &ClaimInput) -> Result<ResetClaimRow, ResetClaimError> {
        let context = &input.context;
        let queue_depth = context.queued_work;
        let choice = match claim_gate(context) {
            Ok(choice) => choice,
            Err(reason) => {
                tracing::info!(
                    target: AUDIT_TARGET,
                    event = "reset_claim_skipped",
                    account = %input.account,
                    trigger = input.trigger.as_str(),
                    queue_depth,
                    skip_reason = reason.code(),
                    "a banked reset was not claimed"
                );
                return Err(ResetClaimError::Skipped(ClaimSkip::Gate(reason)));
            }
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let reserved = self
            .store()
            .reserve(&NewResetClaim {
                org_id: &self.org_id,
                request_id: &request_id,
                account: &input.account,
                grant_id: &choice.grant.id,
                grant_kind: choice.grant.kind,
                grant_ends_at_ms: choice.grant.ends_at_ms,
                trigger: input.trigger,
                queue_depth,
                limited_window: Some(&choice.limited_window),
                natural_reset_at_ms: choice.natural_reset_at_ms,
                host: &self.host,
                now_ms: context.now_ms,
            })
            .await?;
        let skip = match reserved {
            ResetReserveOutcome::Reserved => None,
            ResetReserveOutcome::ClaimAlreadyOpen { request_id } => {
                Some(ClaimSkip::ClaimAlreadyOpen { request_id })
            }
            ResetReserveOutcome::Frozen { request_id } => {
                Some(ClaimSkip::AccountFrozen { request_id })
            }
        };
        if let Some(skip) = skip {
            tracing::warn!(
                target: AUDIT_TARGET,
                event = "reset_claim_skipped",
                account = %input.account,
                trigger = input.trigger.as_str(),
                queue_depth,
                skip_reason = skip.code(),
                "a banked reset was not claimed"
            );
            return Err(ResetClaimError::Skipped(skip));
        }
        // The row is committed: from here on the claim can always be found.
        let prefix = &request_id[..8];
        tracing::info!(
            target: AUDIT_TARGET,
            event = "reset_claim_submitted",
            account = %input.account,
            trigger = input.trigger.as_str(),
            queue_depth,
            grant_kind = choice.grant.kind.unwrap_or("unknown"),
            grant_ends_at_ms = choice.grant.ends_at_ms,
            limited_window = %choice.limited_window,
            natural_reset_at_ms = choice.natural_reset_at_ms,
            request_id_prefix = prefix,
            "claiming a banked reset"
        );
        let send = ResetClaimSend {
            account: input.account.clone(),
            grant_id: choice.grant.id.clone(),
            request_id: request_id.clone(),
        };
        let mut last_unknown = String::new();
        for attempt in 1..=self.send_attempts {
            if !self.store().record_send_attempt(&self.org_id, &request_id, now_ms()).await? {
                return Err(ResetClaimError::Skipped(ClaimSkip::Superseded));
            }
            match self.transport.send(&send).await {
                ClaimSendOutcome::Answered {
                    result,
                    reason,
                    resets_left,
                    cleared,
                } if KNOWN_RESULTS.contains(&result.as_str()) => {
                    let cleared = (!cleared.is_empty()).then(|| cleared.join(","));
                    return self
                        .settle(
                            &input.account,
                            &request_id,
                            ResetClaimAnswer {
                                result: &result,
                                reason: reason.as_deref(),
                                resets_left,
                                cleared: cleared.as_deref(),
                                detail: None,
                            },
                        )
                        .await;
                }
                ClaimSendOutcome::Answered { result, .. } => {
                    // A delivered answer that does not say whether a reset
                    // was spent: never resent, the account is frozen.
                    last_unknown = format!("an unrecognized result {result:?}");
                    break;
                }
                ClaimSendOutcome::Refused { status, message } => {
                    let detail = format!("HTTP {status}: {message}");
                    return self
                        .settle(
                            &input.account,
                            &request_id,
                            ResetClaimAnswer {
                                result: "refused",
                                detail: Some(&fit(&detail)),
                                ..ResetClaimAnswer::default()
                            },
                        )
                        .await;
                }
                ClaimSendOutcome::Unknown { detail } => {
                    tracing::warn!(
                        target: AUDIT_TARGET,
                        event = "reset_claim_unknown",
                        account = %input.account,
                        attempt,
                        request_id_prefix = prefix,
                        "no answer to a reset claim; the same id is sent again"
                    );
                    last_unknown = detail;
                    if attempt < self.send_attempts && !self.retry_delay.is_zero() {
                        tokio::time::sleep(self.retry_delay).await;
                    }
                }
            }
        }
        let detail = fit(&last_unknown);
        self.store().mark_unknown(&self.org_id, &request_id, &detail, now_ms()).await?;
        tracing::error!(
            target: AUDIT_TARGET,
            event = "reset_claim_frozen",
            account = %input.account,
            request_id_prefix = prefix,
            "a reset claim's outcome is unknown; the account is frozen for claims until the \
             operator clears it"
        );
        Err(ResetClaimError::Skipped(ClaimSkip::OutcomeUnknown {
            request_id,
        }))
    }

    async fn settle(
        &self,
        account: &str,
        request_id: &str,
        answer: ResetClaimAnswer<'_>,
    ) -> Result<ResetClaimRow, ResetClaimError> {
        if !self.store().settle(&self.org_id, request_id, &answer, now_ms()).await? {
            return Err(ResetClaimError::Skipped(ClaimSkip::Superseded));
        }
        tracing::info!(
            target: AUDIT_TARGET,
            event = "reset_claim_outcome",
            account,
            result = answer.result,
            reason = answer.reason,
            resets_left = answer.resets_left,
            cleared = answer.cleared,
            request_id_prefix = &request_id[..8.min(request_id.len())],
            "a reset claim was answered"
        );
        self.store()
            .get(&self.org_id, request_id)
            .await?
            .ok_or(ResetClaimError::Skipped(ClaimSkip::Superseded))
    }

    /// The operator clears the account's frozen (or stuck open) claim,
    /// saying what they found (`detail`). Answers the cleared claim's id.
    pub async fn clear(
        &self,
        account: &str,
        detail: &str,
    ) -> Result<Option<String>, ResetClaimError> {
        let cleared = self.store().clear(&self.org_id, account, &fit(detail), now_ms()).await?;
        if let Some(id) = &cleared {
            tracing::info!(
                target: AUDIT_TARGET,
                event = "reset_claim_cleared",
                account,
                request_id_prefix = &id[..8.min(id.len())],
                "a frozen reset claim was cleared by the operator"
            );
        }
        Ok(cleared)
    }
}

/// One line of at most 200 characters, with control characters removed.
fn fit(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(200).collect()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const HOUR: i64 = 3_600_000;

    fn grant(id: &str, clears: &[&'static str], ends_h: i64) -> ClaudeResetGrant {
        ClaudeResetGrant {
            id: id.into(),
            kind: Some("full"),
            resets_left: 1,
            ends_at_ms: Some(NOW + ends_h * HOUR),
            clears: clears.to_vec(),
            usable_now: true,
            use_requires_limit: false,
            paused: false,
        }
    }

    fn window(name: &str, utilization: f64, reset_h: i64) -> LimitWindowState {
        LimitWindowState {
            name: name.into(),
            utilization,
            rejected: false,
            resets_at_ms: Some(NOW + reset_h * HOUR),
        }
    }

    fn context() -> ClaimContext {
        ClaimContext {
            queued_work: 3,
            can_launch: true,
            windows: vec![window("five_hour", 0.2, 3), window("seven_day", 1.0, 40)],
            grants: vec![grant("g-full", &["five_hour", "seven_day"], 30)],
            now_ms: NOW,
        }
    }

    /// CLD-M11 (`claim_requires_queued_work_and_the_account_at_its_limit`),
    /// the gate half: each condition of CLD-AREQ17 alone refuses, with its
    /// own reason, and the soonest-expiring grant that clears the limited
    /// window is chosen. Falsifying mutations: dropping the queue check
    /// claims with `queued_work = 0`; reading `at_limit` as "above the
    /// floor" claims at 95 %; dropping the 4-hour rule claims a window that
    /// resets in 3 hours.
    #[test]
    fn claim_requires_queued_work_and_the_account_at_its_limit() {
        let choice = claim_gate(&context()).expect("the gate passes");
        assert_eq!(choice.grant.id, "g-full");
        assert_eq!(choice.limited_window, "seven_day");
        assert_eq!(choice.natural_reset_at_ms, Some(NOW + 40 * HOUR));

        let refused = |change: &dyn Fn(&mut ClaimContext)| {
            let mut c = context();
            change(&mut c);
            claim_gate(&c).expect_err("refused")
        };
        assert_eq!(refused(&|c| c.queued_work = 0), SkipReason::NoQueuedWork);
        assert_eq!(refused(&|c| c.can_launch = false), SkipReason::CannotLaunch);
        assert_eq!(
            refused(&|c| c.windows[1].utilization = 0.95),
            SkipReason::NotAtLimit
        );
        assert_eq!(
            refused(&|c| c.windows[1].resets_at_ms = Some(NOW + 4 * HOUR)),
            SkipReason::ResetsSoon
        );
        assert_eq!(
            refused(&|c| c.grants[0].usable_now = false),
            SkipReason::NoUsableGrant
        );
        assert_eq!(
            refused(&|c| c.grants[0].paused = true),
            SkipReason::NoUsableGrant
        );
        assert_eq!(
            refused(&|c| c.grants[0].resets_left = 0),
            SkipReason::NoUsableGrant
        );
        assert_eq!(
            refused(&|c| c.grants[0].ends_at_ms = Some(NOW)),
            SkipReason::NoUsableGrant,
            "an expired grant"
        );
        assert_eq!(
            refused(&|c| c.grants[0].clears = vec!["five_hour"]),
            SkipReason::NoUsableGrant,
            "a grant that clears another window"
        );
        assert_eq!(refused(&|c| c.grants.clear()), SkipReason::NoUsableGrant);

        // A rejected status is at the limit, whatever the share says.
        let mut c = context();
        c.windows[1].utilization = 0.5;
        c.windows[1].rejected = true;
        assert!(claim_gate(&c).is_ok());
        // The weekly window resetting in 4.5 hours still counts.
        let mut c = context();
        c.windows[1].resets_at_ms = Some(NOW + 4 * HOUR + 30 * 60_000);
        assert_eq!(claim_gate(&c).unwrap().limited_window, "seven_day");
        // Of two usable grants, the sooner expiry.
        let mut c = context();
        c.grants.push(grant("g-soon", &["seven_day"], 5));
        assert_eq!(claim_gate(&c).unwrap().grant.id, "g-soon");
    }

    /// The operator's rule (2026-12-10, cloud-mgr's live check on m1-mini):
    /// only the weekly (`seven_day`) window decides a claim. The live case:
    /// the five-hour window at 100 % and resetting within 4 hours, the weekly
    /// at 87 % with its reset days away, is `not_at_limit` (the defect read
    /// it as `resets_soon`); a five-hour limit that lasts more than 4 hours
    /// is no reason to claim either (it would have claimed); and a grant
    /// that clears only the five-hour window is not usable for the weekly.
    #[test]
    fn claim_uses_the_seven_day_window_only() {
        let refused = |windows: Vec<LimitWindowState>, grants: Vec<ClaudeResetGrant>| {
            claim_gate(&ClaimContext {
                windows,
                grants,
                ..context()
            })
        };
        let both = || vec![grant("g-full", &["five_hour", "seven_day"], 30)];
        // The live niki-f reading.
        assert_eq!(
            refused(
                vec![window("five_hour", 1.0, 2), window("seven_day", 0.87, 80)],
                both()
            ),
            Err(SkipReason::NotAtLimit)
        );
        // A five-hour limit lasting more than 4 hours is no claim reason.
        assert_eq!(
            refused(
                vec![window("five_hour", 1.0, 5), window("seven_day", 0.5, 80)],
                both()
            ),
            Err(SkipReason::NotAtLimit)
        );
        // The weekly window decides, whatever the five-hour one does.
        let chosen = refused(
            vec![window("five_hour", 1.0, 1), window("seven_day", 1.0, 40)],
            both(),
        )
        .expect("claimed for the weekly window");
        assert_eq!(chosen.limited_window, "seven_day");
        assert_eq!(chosen.natural_reset_at_ms, Some(NOW + 40 * HOUR));
        // The weekly reset within 4 hours is waited out.
        assert_eq!(
            refused(vec![window("seven_day", 1.0, 3)], both()),
            Err(SkipReason::ResetsSoon)
        );
        // A grant that clears only the five-hour window does not help.
        assert_eq!(
            refused(
                vec![window("five_hour", 1.0, 5), window("seven_day", 1.0, 40)],
                vec![grant("g-session", &["five_hour"], 30)],
            ),
            Err(SkipReason::NoUsableGrant)
        );
    }
}
