// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-cooperative server-crash recovery — Task-Resource-Management M9 (§9).
//!
//! A hot upgrade is the *cooperative* case of crash recovery: the outgoing
//! replica publishes a successor and extends the salvage window so in-flight
//! sessions ride through untouched (Durable §6). The **non-cooperative** case —
//! a replica that crashes *without* publishing a successor or extending the
//! window — uses the **same mechanism at the default salvage window**, so crash
//! and upgrade differ only in latency and setting, not in kind (§9).
//!
//! This module is the **pure decision logic** for that non-cooperative path,
//! composed over the REAL fencing/lease/ledger primitives it reuses — it adds no
//! new table and reimplements none of them:
//!
//! - **Lease-expiry takeover (§9).** [`take_over_crashed_shard`] composes the
//!   REAL [`crate::shards::ShardStore`] leaderless claim (`FOR UPDATE SKIP
//!   LOCKED` / the portable conditional `UPDATE`): a peer claims the crashed
//!   owner's shard **only when its `lease_deadline` has expired in database
//!   time**, and the claim atomically **bumps the epoch**. The salvage window
//!   for the ensuing reconcile pass is decided by [`classify_handoff`] over the
//!   REAL [`crate::shards::SalvageWindowStore`]: a still-active coordinated
//!   extension means a *cooperative* handoff (honour the longer window), its
//!   absence means a *non-cooperative crash* (the **default** salvage window).
//!   This is the exact rule the reconciler's `effective_salvage_window` applies,
//!   lifted to the takeover decision.
//! - **Revived crashed owner is fenced (§9 / §8.2 / Durable §4).** The bumped
//!   shard epoch means the revived owner's now-stale epoch is rejected by BOTH
//!   the executor-side [`crate::executor_epoch::ExecutorEpochStore`] and, for a
//!   session the new owner recovered, the session-sink
//!   [`crate::session_fence::SessionEpochStore`] — no server-level split-brain.
//!   This module carries no fence of its own; it drives those real stores.
//! - **In-flight `creating` ops (§9 / §4/§5).** An op the crash left mid-flight
//!   is resolved through the REAL [`crate::operations::OperationsStore`]: a
//!   crashed worker's `running` op (its claim expired in DB time) is reclaimed
//!   to `queued` and re-run under the SAME stable provider idempotency token (a
//!   duplicate provider call is a no-op), and an ambiguous-timeout op is left
//!   `uncertain` for the reconciler's adopt-by-tag resolution — **never** a
//!   blind second create.
//! - **Salvage vs recover (§9).** [`classify_salvage`] decides, for each agent
//!   on the crashed server, whether it re-heartbeat within the (default or
//!   extended) salvage window — [`SalvageDisposition::Salvage`], re-adopt its
//!   lease — or is still unreachable past it —
//!   [`SalvageDisposition::Recover`], hand off to the §8 fence → STONITH →
//!   resume path ([`crate::session_fence::classify_liveness`] /
//!   [`crate::session_fence::RestartCoordinator`]).
//! - **Account affinity across the restore (`RAR-AREQ6`).**
//!   [`resume_session_account_affinity`] re-binds a `Dormant` session's
//!   persisted `associated_account` as it goes `Dormant` → `Resuming`, and
//!   [`mark_resumed_session_live`] completes `Resuming` → `Live`. Providers
//!   partition prompt caches per account, so the restore never re-runs
//!   stateless account selection: it keeps the persisted account whenever the
//!   registry still holds it and the session's persisted repository LLM policy
//!   still permits it, and only then falls back — strictly inside that policy —
//!   recording `SessionAccountSwitched(reason = "resume_account_unavailable")`.

use std::time::Duration;

use ah_domain_types::{
    AccountLineageReason, DurableAccountEventCodec, SessionAccountAffinity, SessionAccountEvent,
    account_label,
};
use sqlx::AnyPool;

use crate::db_time::db_now;
use crate::models::SessionStore;
use crate::session_events::{SessionEventError, SessionEventStore};
use crate::shards::{SalvageWindowStore, ShardError, ShardResult, ShardStore};

/// The session statuses that mean `Dormant`: no live process, durable history,
/// resumable. A daemon or host crash leaves a session `interrupted`
/// ([`SessionStore::mark_running_sessions_interrupted`]); a deliberate stop
/// leaves it `stopped`; a park leaves it `paused`
/// (`specs/Session-Activity-States.md` § A stop or a lost execution does not
/// end a session).
pub const DORMANT_SESSION_STATUSES: &[&str] = &["paused", "stopped", "interrupted"];

/// The transient `Resuming` status.
pub const RESUMING_SESSION_STATUS: &str = "resuming";

/// The `Live` status a resumed session ends in.
pub const LIVE_SESSION_STATUS: &str = "running";

/// Statuses a launch may (re)bind an account in without a `Dormant`
/// transition: a fresh launch, or a continuation whose resumer already moved
/// the session to `Resuming`.
const LAUNCHABLE_SESSION_STATUSES: &[&str] = &["queued", "provisioning", "running", "resuming"];

/// One account the credential registry can bind at resume time.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResumeAccountCandidate {
    /// The account label.
    pub account: String,
    /// Its upstream provider, when known.
    pub provider: Option<String>,
    /// `false` when the account is inactive, expired or its credential cannot
    /// be read, so it must not be bound.
    pub usable: bool,
}

/// What the resumed agent's LLM proxy is seeded with
/// (`llm_api_proxy::proxy::DynamicCredentialSource`): the bound primary
/// account and the session's **persisted** repository LLM policy, so runtime
/// credential switching after the restore stays inside
/// $\text{EffectiveAccounts}(S)$ over the session's cumulative
/// $\text{GovernedRepos}(S)$ instead of whatever a fresh launch would resolve.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DynamicCredentialSeed {
    /// The account the proxy serves first.
    pub primary_account_name: String,
    /// The account labels the proxy may switch to; `None` when the persisted
    /// policy restricts no account.
    pub permitted_accounts: Option<Vec<String>>,
}

/// The account a restored session is bound to.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResumedAccountBinding {
    /// The bound account.
    pub account: String,
    /// Its upstream provider, when known.
    pub provider: Option<String>,
    /// The persisted account the session could not be re-bound to, when the
    /// restore fell back to an alternate.
    pub switched_from: Option<String>,
    /// The `SessionAccountSwitched(reason = "resume_account_unavailable")`
    /// event recorded for a fallback (already appended to the durable log).
    pub account_switched_event: Option<SessionAccountEvent>,
    /// The proxy seed for the resumed agent.
    pub credential_seed: DynamicCredentialSeed,
    /// The session's affinity after the binding (as persisted).
    pub affinity: SessionAccountAffinity,
    /// `true` when this call moved the session `Dormant` → `Resuming`.
    pub transitioned_from_dormant: bool,
    /// When the session was parked until a rate-limit reset (`RAR5`), the
    /// outcome this resume recorded for that wait-out
    /// (`SessionRateLimitWaitCompleted`).
    pub completed_rate_limit_wait: Option<ah_domain_types::RateLimitWaitOutcome>,
}

/// Why a session's account could not be re-bound on resume.
#[derive(Debug, thiserror::Error)]
pub enum ResumeAccountError {
    /// No session with that id exists in the tenant.
    #[error("cannot resume unknown session {0}")]
    SessionNotFound(String),
    /// The session has ended (`completed`, `cancelled`, ...) and is not
    /// resumable, or another resumer claimed the `Dormant` session first.
    #[error("session {session_id} is not resumable from status '{status}'")]
    NotResumable {
        /// The session.
        session_id: String,
        /// Its status.
        status: String,
    },
    /// Neither the persisted account nor any alternate permitted by the
    /// session's persisted repository LLM policy is available; the session
    /// stays `Dormant` rather than resuming on a forbidden account.
    #[error(
        "session {session_id} cannot be resumed: its account {} is unavailable and no other \
         account permitted by its repository LLM policy ({}) is usable",
        previous.as_deref().unwrap_or("(none)"),
        permitted.as_ref().map_or_else(|| "unrestricted".to_string(), |p| p.join(", "))
    )]
    NoPermittedAccount {
        /// The session.
        session_id: String,
        /// Its persisted account.
        previous: Option<String>,
        /// Its persisted $\text{EffectiveAccounts}(S)$.
        permitted: Option<Vec<String>>,
    },
    /// The fallback selector returned an account outside the permitted set
    /// (a defect in the caller); refused rather than bound.
    #[error("the resume fallback chose '{0}', which the session's policy does not permit")]
    FallbackOutsidePermitted(String),
    /// A database error.
    #[error(transparent)]
    Db(#[from] crate::Error),
    /// A durable event-log error.
    #[error(transparent)]
    Events(#[from] SessionEventError),
}

/// Re-bind a session's persisted `associated_account` as it is restored
/// (`specs/Session-Lifecycle.md` § Resume / Continuation and Account Affinity;
/// `specs/Credentials-Management.md` § Durable Persistence and Lifecycle
/// Preservation, item 2).
///
/// 1. A `Dormant` session (see [`DORMANT_SESSION_STATUSES`], e.g. `interrupted`
///    after a daemon or host crash) is moved to `Resuming` atomically; a
///    session a resumer already moved to `Resuming`, or that is being launched,
///    is re-bound in place; an ended session is refused.
/// 2. The persisted account is kept when the registry still holds it as
///    usable and the session's **persisted** policy permits it — whatever the
///    other accounts' health or quota. Stateless selection is never run for an
///    available account, because switching would discard its warm prompt
///    cache.
/// 3. Otherwise `select_fallback` chooses among the usable accounts the
///    persisted policy permits (normally
///    `ah_credentials::selection::select_permitted_fallback`); the switch is
///    persisted on the session row and appended to the durable event log as
///    `SessionAccountSwitched(reason = "resume_account_unavailable")`. With no
///    permitted account the session is returned to its `Dormant` status and
///    [`ResumeAccountError::NoPermittedAccount`] is returned.
///
/// The returned [`DynamicCredentialSeed`] carries the persisted policy into
/// the resumed agent's LLM proxy. Complete the restore with
/// [`mark_resumed_session_live`] once the agent process runs.
pub async fn resume_session_account_affinity(
    store: &SessionStore,
    events: &SessionEventStore<'_>,
    codec: DurableAccountEventCodec,
    session_id: &str,
    registry: &[ResumeAccountCandidate],
    select_fallback: impl FnOnce(&[ResumeAccountCandidate]) -> Option<String>,
    at_ms: u64,
) -> Result<ResumedAccountBinding, ResumeAccountError> {
    let record = store
        .get(session_id)
        .await?
        .ok_or_else(|| ResumeAccountError::SessionNotFound(session_id.to_string()))?;
    let previous_status = record.status.clone();
    let transitioned_from_dormant = if DORMANT_SESSION_STATUSES.contains(&previous_status.as_str())
    {
        // Dormant -> Resuming, claimed atomically so a concurrent resumer of
        // the same session loses instead of binding twice.
        if !store
            .compare_and_set_status(
                session_id,
                &[previous_status.as_str()],
                RESUMING_SESSION_STATUS,
            )
            .await?
        {
            return Err(ResumeAccountError::NotResumable {
                session_id: session_id.to_string(),
                status: previous_status,
            });
        }
        true
    } else if LAUNCHABLE_SESSION_STATUSES.contains(&previous_status.as_str()) {
        false
    } else {
        return Err(ResumeAccountError::NotResumable {
            session_id: session_id.to_string(),
            status: previous_status,
        });
    };

    // A session parked until a rate-limit reset (`RAR5`) ends its wait-out on
    // this resume, whichever path resumed it.
    let parked_wait = match events.replay_account_lineage(codec, session_id).await {
        Ok(replay) => replay
            .active_wait()
            .filter(|wait| wait.mode == ah_domain_types::RateLimitWaitMode::ParkDormant)
            .cloned(),
        Err(error) => {
            if transitioned_from_dormant {
                store
                    .compare_and_set_status(
                        session_id,
                        &[RESUMING_SESSION_STATUS],
                        &previous_status,
                    )
                    .await?;
            }
            return Err(error.into());
        }
    };
    let outcome = bind_resumed_account(
        store,
        (events, codec),
        session_id,
        record.account_affinity(),
        registry,
        select_fallback,
        at_ms,
    )
    .await;
    match outcome {
        Ok(mut binding) => {
            binding.transitioned_from_dormant = transitioned_from_dormant;
            if let Some(wait) = parked_wait {
                let outcome = if binding.account == wait.account {
                    ah_domain_types::RateLimitWaitOutcome::ResumedSameAccount
                } else {
                    ah_domain_types::RateLimitWaitOutcome::Cancelled
                };
                // The binding stands either way: a wait-out whose end could
                // not be recorded is ended by the daemon's wake-up worker.
                match crate::rate_limit_parking::complete_rate_limit_wait(
                    events,
                    codec,
                    session_id,
                    &wait.account,
                    outcome,
                    at_ms,
                )
                .await
                {
                    Ok(_) => binding.completed_rate_limit_wait = Some(outcome),
                    Err(error) => tracing::warn!(
                        session_id,
                        %error,
                        "could not record the end of the session's rate-limit park"
                    ),
                }
            }
            Ok(binding)
        }
        Err(error) => {
            if transitioned_from_dormant {
                // Leave the session Dormant (as it was), never half-resumed.
                store
                    .compare_and_set_status(
                        session_id,
                        &[RESUMING_SESSION_STATUS],
                        &previous_status,
                    )
                    .await?;
            }
            Err(error)
        }
    }
}

async fn bind_resumed_account(
    store: &SessionStore,
    (events, codec): (&SessionEventStore<'_>, DurableAccountEventCodec),
    session_id: &str,
    affinity: SessionAccountAffinity,
    registry: &[ResumeAccountCandidate],
    select_fallback: impl FnOnce(&[ResumeAccountCandidate]) -> Option<String>,
    at_ms: u64,
) -> Result<ResumedAccountBinding, ResumeAccountError> {
    let usable_and_permitted = |candidate: &ResumeAccountCandidate| {
        candidate.usable && affinity.permits(&candidate.account, candidate.provider.as_deref())
    };

    // The persisted account, when it is still available and permitted.
    if let Some(account) = affinity.associated_account.as_deref() {
        if let Some(candidate) =
            registry.iter().find(|c| c.account == account && usable_and_permitted(c))
        {
            let provider =
                candidate.provider.clone().or_else(|| affinity.associated_provider.clone());
            return Ok(ResumedAccountBinding {
                account: account.to_string(),
                provider,
                switched_from: None,
                account_switched_event: None,
                credential_seed: credential_seed(account, &affinity),
                affinity,
                transitioned_from_dormant: false,
                completed_rate_limit_wait: None,
            });
        }
    }

    // Fallback strictly inside the persisted policy.
    let permitted: Vec<ResumeAccountCandidate> = registry
        .iter()
        .filter(|c| Some(c.account.as_str()) != affinity.associated_account.as_deref())
        .filter(|c| usable_and_permitted(c))
        .cloned()
        .collect();
    let no_permitted = || ResumeAccountError::NoPermittedAccount {
        session_id: session_id.to_string(),
        previous: affinity.associated_account.clone(),
        permitted: affinity.effective_allowed_accounts.clone(),
    };
    if permitted.is_empty() {
        return Err(no_permitted());
    }
    let chosen = select_fallback(&permitted).ok_or_else(no_permitted)?;
    let chosen = permitted
        .iter()
        .find(|candidate| candidate.account == chosen)
        .cloned()
        .ok_or(ResumeAccountError::FallbackOutsidePermitted(chosen))?;

    let (switched_from, event) = match affinity.associated_account.clone() {
        Some(previous) => {
            store
                .record_account_switch(
                    session_id,
                    &chosen.account,
                    chosen.provider.as_deref(),
                    AccountLineageReason::ResumeAccountUnavailable,
                    at_ms,
                )
                .await?;
            let event = SessionAccountEvent::SessionAccountSwitched {
                from_account: Some(previous.clone()),
                to_account: chosen.account.clone(),
                provider: chosen.provider.clone(),
                reason: AccountLineageReason::ResumeAccountUnavailable,
            };
            events.append_account_event(codec, session_id, &event, at_ms).await?;
            (Some(previous), Some(event))
        }
        None => {
            // A session that never recorded a binding gets its first one.
            let mut first = affinity.clone();
            first.bind(
                chosen.account.clone(),
                chosen.provider.clone(),
                AccountLineageReason::Initial,
                at_ms,
            );
            store.record_account_affinity(session_id, &first).await?;
            (None, None)
        }
    };
    let affinity = store
        .account_affinity(session_id)
        .await?
        .ok_or_else(|| ResumeAccountError::SessionNotFound(session_id.to_string()))?;
    Ok(ResumedAccountBinding {
        credential_seed: credential_seed(&chosen.account, &affinity),
        account: chosen.account,
        provider: chosen.provider,
        switched_from,
        account_switched_event: event,
        affinity,
        transitioned_from_dormant: false,
        completed_rate_limit_wait: None,
    })
}

/// The proxy seed: the bound account plus the persisted permitted labels.
fn credential_seed(account: &str, affinity: &SessionAccountAffinity) -> DynamicCredentialSeed {
    DynamicCredentialSeed {
        primary_account_name: account.to_string(),
        permitted_accounts: affinity.effective_allowed_accounts.as_ref().map(|allowed| {
            let mut labels: Vec<String> = Vec::with_capacity(allowed.len());
            for token in allowed {
                let label = account_label(token).to_string();
                if !labels.contains(&label) {
                    labels.push(label);
                }
            }
            labels
        }),
    }
}

/// Complete a restore: `Resuming` → `Live` (`running`). Returns `false` when
/// the session was not `Resuming` (another owner already completed or
/// abandoned the resume), changing nothing.
pub async fn mark_resumed_session_live(
    store: &SessionStore,
    session_id: &str,
) -> crate::Result<bool> {
    store
        .compare_and_set_status(session_id, &[RESUMING_SESSION_STATUS], LIVE_SESSION_STATUS)
        .await
}

/// Which flavour of ownership handoff a peer is performing when it claims a
/// shard whose owner is no longer renewing (§9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffKind {
    /// A **cooperative** hot-upgrade handoff: the outgoing owner pre-published a
    /// successor and DURABLY extended the salvage window for the drain interval
    /// (Durable §6). An extension is still active in database time, so the peer
    /// honours the longer window and in-flight sessions ride through untouched.
    Cooperative,
    /// A **non-cooperative** crash: the owner crashed WITHOUT publishing a
    /// successor or extending the window. No extension is active, so the peer
    /// takes over at the **default** salvage window (§9). This is the counterpart
    /// this module exists for.
    NonCooperative,
}

impl HandoffKind {
    /// `true` for the non-cooperative crash path (no pre-published successor).
    pub fn is_non_cooperative(self) -> bool {
        matches!(self, HandoffKind::NonCooperative)
    }
}

/// The outcome of a peer's attempt to take over a (possibly crashed) owner's
/// shard (§9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverOutcome {
    /// `true` when this peer won ownership — the shard was unowned or its lease
    /// had expired in DB time, so the atomic claim applied and bumped the epoch.
    /// `false` when a live peer still holds the lease (no crash to recover from).
    pub took_over: bool,
    /// The shard epoch AFTER the attempt: the bumped epoch on a win (the epoch
    /// the new owner acts under and that fences the revived crashed owner), or
    /// the current owner's epoch when the claim was skipped.
    pub epoch: i64,
    /// The owning node AFTER the attempt.
    pub owner_node: Option<String>,
    /// Whether this was a cooperative handoff or a non-cooperative crash, decided
    /// from the durable salvage-window extension store.
    pub handoff: HandoffKind,
    /// The EFFECTIVE salvage window the ensuing reconcile/salvage pass must use:
    /// the coordinated-upgrade extension while one is active (cooperative), else
    /// the caller-supplied default (non-cooperative crash). Exactly the rule the
    /// reconciler's `effective_salvage_window` applies.
    pub salvage_window: Duration,
}

/// Classify a shard handoff as cooperative vs non-cooperative and compute the
/// effective salvage window, composing the REAL [`SalvageWindowStore`] (§9 /
/// Durable §6).
///
/// A coordinated hot upgrade publishes a durable salvage-window extension for
/// the deployment (via `publish_upgrade_salvage_extension`); while that
/// extension is still active in **database time** the handoff is
/// [`HandoffKind::Cooperative`] and the effective window is `max(default,
/// extended)`. When no extension is active the owner crashed *non-cooperatively*
/// and the effective window is exactly `default_salvage_window` — the §9
/// "default salvage window" the non-cooperative path takes over at.
pub async fn classify_handoff(
    pool: &AnyPool,
    deployment_id: &str,
    default_salvage_window: Duration,
) -> ShardResult<(HandoffKind, Duration)> {
    let salvage = SalvageWindowStore::new(pool);
    match salvage.active_window_secs(deployment_id).await? {
        Some(secs) if secs > 0 => {
            let extended = Duration::from_secs(secs as u64);
            // A cooperative extension only *widens* the window; it never shortens
            // below the configured default (mirrors the reconciler).
            Ok((
                HandoffKind::Cooperative,
                extended.max(default_salvage_window),
            ))
        }
        _ => Ok((HandoffKind::NonCooperative, default_salvage_window)),
    }
}

/// `true` when the shard has an owner whose `lease_deadline` has already expired
/// in **database time** — i.e. the owner is no longer renewing (crashed), so a
/// peer's takeover is warranted (§9). Composes the REAL [`ShardStore`] +
/// [`db_now`]; the expiry comparison is done against database time, never a host
/// clock, exactly like the atomic claim's `WHERE`.
///
/// Returns `false` for a shard that is unowned (nothing to take over from), that
/// has no deadline, or whose owner's lease is still live.
pub async fn shard_owner_lease_expired(
    pool: &AnyPool,
    cell_id: &str,
    shard_id: &str,
) -> ShardResult<bool> {
    let shards = ShardStore::new(pool);
    let shard = shards
        .get(cell_id, shard_id)
        .await?
        .ok_or_else(|| ShardError::NotFound(shard_id.to_string()))?;
    if shard.owner_node.is_none() {
        return Ok(false);
    }
    let Some(deadline) = shard.lease_deadline.as_deref() else {
        return Ok(false);
    };
    let now = db_now(pool).await?;
    // Both are the SAME ISO-8601 database-time string format the table stores,
    // so a lexicographic compare is a chronological compare.
    Ok(deadline < now.as_str())
}

/// **Lease-expiry takeover (§9).** A peer claims a (possibly crashed) owner's
/// shard, bumps the epoch, and reports the salvage window the ensuing
/// reconcile/salvage pass must run under.
///
/// This composes the REAL machinery end to end and adds only the non-cooperative
/// decision on top:
///
/// 1. **Claim leaderlessly** via [`ShardStore::claim`] — the single atomic
///    conditional `UPDATE` that wins ONLY when the shard is unowned or its lease
///    has expired in database time, and that **bumps the epoch** on a win. If a
///    live peer still owns it (`took_over = false`) there is no crash to recover
///    and the epoch is left untouched.
/// 2. **Classify the handoff** via [`classify_handoff`] over the durable
///    [`SalvageWindowStore`]: a still-active coordinated extension → cooperative
///    (honour the longer window); its absence → non-cooperative crash → the
///    `default_salvage_window`.
///
/// The bumped epoch is what fences a revived crashed owner at the executor-side
/// ([`crate::executor_epoch::ExecutorEpochStore`]) and session-sink
/// ([`crate::session_fence::SessionEpochStore`]) gates; this function does not
/// fence anything itself — it drives the real claim and hands the caller the
/// bumped epoch + the window to reconcile under.
pub async fn take_over_crashed_shard(
    pool: &AnyPool,
    cell_id: &str,
    shard_id: &str,
    new_owner: &str,
    lease_ttl_secs: i64,
    deployment_id: &str,
    default_salvage_window: Duration,
) -> ShardResult<TakeoverOutcome> {
    let shards = ShardStore::new(pool);
    // The atomic claim is the authority for "is the lease expired?": it wins iff
    // the shard is unowned / its lease expired in DB time, bumping the epoch.
    let claim = shards.claim(cell_id, shard_id, new_owner, lease_ttl_secs).await?;
    let (handoff, salvage_window) =
        classify_handoff(pool, deployment_id, default_salvage_window).await?;
    Ok(TakeoverOutcome {
        took_over: claim.claimed,
        epoch: claim.epoch,
        owner_node: claim.owner_node,
        handoff,
        salvage_window,
    })
}

/// The disposition of one agent on the crashed server (§9): salvage it (re-adopt
/// its lease under the new owner) or recover it (hand off to the §8 restart
/// path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SalvageDisposition {
    /// The agent re-heartbeat / reconnected to the new owner **within** the
    /// salvage window — the new owner re-adopts its lease; it is NOT reaped and
    /// NOT restarted (§9). This is the counterpart of the cooperative-upgrade
    /// "do not reap a bounced-but-reconnecting executor" rule at the default
    /// window.
    Salvage,
    /// The agent is still unreachable **past** the salvage window — recover it
    /// via §8 (fence → STONITH → resume), never salvage. Feed this into
    /// [`crate::session_fence::classify_liveness`] /
    /// [`crate::session_fence::RestartCoordinator`].
    Recover,
}

impl SalvageDisposition {
    /// `true` when the agent is salvageable (re-heartbeat within the window).
    pub fn is_salvage(self) -> bool {
        matches!(self, SalvageDisposition::Salvage)
    }
}

/// Decide whether an agent on the crashed server is salvaged or recovered (§9).
///
/// `elapsed_since_last_heartbeat` is measured from the agent's most recent
/// heartbeat/reconnect to the new owner. When it is within `salvage_window` the
/// agent re-heartbeat in time → [`SalvageDisposition::Salvage`]; past the window
/// it is still unreachable → [`SalvageDisposition::Recover`] (the §8 path).
///
/// The `salvage_window` is the EFFECTIVE window from [`take_over_crashed_shard`]
/// (default on a non-cooperative crash, extended on a cooperative handoff), and
/// is constrained `>= reattach_window` upstream, so an agent the presence
/// subsystem still considers reattachable is never pushed onto the recover path.
pub fn classify_salvage(
    elapsed_since_last_heartbeat: Duration,
    salvage_window: Duration,
) -> SalvageDisposition {
    if elapsed_since_last_heartbeat <= salvage_window {
        SalvageDisposition::Salvage
    } else {
        SalvageDisposition::Recover
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use crate::shards::{DEFAULT_CELL_ID, ServerNodeStore, shard_id_for};

    const DEPLOYMENT: &str = "deploy-m9";

    async fn seed_shard(pool: &AnyPool, shard_id: &str, owner: &str) -> i64 {
        ServerNodeStore::new(pool).register(owner, "v", "e").await.unwrap();
        let shards = ShardStore::new(pool);
        shards.ensure(DEFAULT_CELL_ID, shard_id, "org", "0").await.unwrap();
        shards.claim(DEFAULT_CELL_ID, shard_id, owner, 300).await.unwrap().epoch
    }

    #[tokio::test]
    async fn take_over_wins_only_on_expiry_and_bumps_epoch() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        let sid = shard_id_for("org", "session", "0");
        let owner_epoch = seed_shard(pool, &sid, "owner-crashed").await;
        assert_eq!(owner_epoch, 1);

        // A live owner's lease is not stealable — no takeover, epoch untouched.
        ServerNodeStore::new(pool).register("peer", "v", "e").await.unwrap();
        let live = take_over_crashed_shard(
            pool,
            DEFAULT_CELL_ID,
            &sid,
            "peer",
            300,
            DEPLOYMENT,
            Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(
            !live.took_over,
            "a live owner's shard must not be taken over"
        );
        assert_eq!(live.epoch, owner_epoch);
        assert_eq!(live.handoff, HandoffKind::NonCooperative);

        // The owner crashes: force its lease deadline into the past in DB time.
        assert!(!shard_owner_lease_expired(pool, DEFAULT_CELL_ID, &sid).await.unwrap());
        ShardStore::new(pool)
            .set_deadline_for_test(DEFAULT_CELL_ID, &sid, -30)
            .await
            .unwrap();
        assert!(shard_owner_lease_expired(pool, DEFAULT_CELL_ID, &sid).await.unwrap());

        // Now the peer takes over: the claim wins and bumps the epoch.
        let took = take_over_crashed_shard(
            pool,
            DEFAULT_CELL_ID,
            &sid,
            "peer",
            300,
            DEPLOYMENT,
            Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(
            took.took_over,
            "the crashed owner's expired shard must be taken over"
        );
        assert_eq!(took.epoch, owner_epoch + 1, "takeover bumps the epoch");
        assert_eq!(took.owner_node.as_deref(), Some("peer"));
        assert_eq!(took.handoff, HandoffKind::NonCooperative);
        assert_eq!(took.salvage_window, Duration::from_secs(120));
    }

    #[tokio::test]
    async fn cooperative_extension_widens_window() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        let default = Duration::from_secs(60);

        // No extension → non-cooperative crash at the default window.
        let (kind, win) = classify_handoff(pool, DEPLOYMENT, default).await.unwrap();
        assert_eq!(kind, HandoffKind::NonCooperative);
        assert_eq!(win, default);

        // A coordinated upgrade publishes a durable extension → cooperative,
        // window widened to the extension.
        SalvageWindowStore::new(pool)
            .extend(DEPLOYMENT, 600, 600, "successor", "v2")
            .await
            .unwrap();
        let (kind, win) = classify_handoff(pool, DEPLOYMENT, default).await.unwrap();
        assert_eq!(kind, HandoffKind::Cooperative);
        assert_eq!(win, Duration::from_secs(600));
    }

    /// A Claude account with the given weekly headroom (`remaining` of 100),
    /// its usage seeded into `limits` as the weekly and rolling 5-hour
    /// windows (one merged snapshot fed both before the account limits store,
    /// AL9).
    fn claude_account(
        name: &str,
        remaining: u64,
        limits: &mut ah_credentials::InMemoryLimitSnapshots,
    ) -> ah_credentials::Account {
        let account =
            ah_credentials::Account::new(name.to_string(), ah_credentials::AgentSoftware::Claude);
        let reading = ah_credentials::RateLimitInfo {
            requests_used: Some(100 - remaining),
            requests_limit: Some(100),
            requests_remaining: Some(remaining),
            reset_at: Some(chrono::Utc::now() + chrono::Duration::hours(2)),
            window_seconds: Some(7 * 24 * 60 * 60),
            observed_at: chrono::Utc::now(),
            usage_percent: Some(u8::try_from(100 - remaining).unwrap_or(100)),
            available_resets: 0,
            reset_expiries: Vec::new(),
        };
        for kind in [
            ah_credentials::account_limits::WindowKind::Weekly,
            ah_credentials::account_limits::WindowKind::Rolling5h,
        ] {
            limits.insert(account.agent, name, kind, "", reading.clone());
        }
        account
    }

    /// The registry view a resume sees for `accounts`.
    fn registry_of(accounts: &[ah_credentials::Account]) -> Vec<ResumeAccountCandidate> {
        accounts
            .iter()
            .map(|account| ResumeAccountCandidate {
                account: account.name.clone(),
                provider: Some("anthropic".to_string()),
                usable: account.status == ah_credentials::AccountStatus::Active,
            })
            .collect()
    }

    /// The production fallback: the scored policy over the permitted accounts.
    fn scored_fallback<'a>(
        accounts: &'a [ah_credentials::Account],
        limits: &'a ah_credentials::InMemoryLimitSnapshots,
    ) -> impl FnOnce(&[ResumeAccountCandidate]) -> Option<String> + 'a {
        move |permitted: &[ResumeAccountCandidate]| {
            let names: Vec<String> = permitted.iter().map(|c| c.account.clone()).collect();
            ah_credentials::select_permitted_fallback(
                accounts,
                &names,
                &ah_credentials::LiveSessionCounts::new(),
                limits,
                &ah_credentials::RotationState::default(),
                &ah_credentials::AgentSoftware::Claude,
                chrono::Utc::now(),
            )
        }
    }

    #[tokio::test]
    async fn test_crash_restore_dormant_to_live_rebinds_persisted_associated_account() {
        use ah_domain_types::{AccountLineageReason, SessionAccountAffinity};
        let db = Database::open_in_memory().await.unwrap();
        let tenant = crate::TenantContext::default();
        let store = SessionStore::new(db.pool(), &tenant);
        let events = SessionEventStore::new(db.pool());

        // A Live session bound to corp-account-a; its governed repositories
        // permit corp-account-a and corp-account-b (never personal-account).
        let mut record =
            crate::SessionRecord::new("corp-session", "running", "2026-10-16T08:00:00Z");
        let mut affinity = SessionAccountAffinity {
            effective_allowed_providers: Some(vec!["anthropic".to_string()]),
            effective_allowed_accounts: Some(vec![
                "claude:corp-account-a".to_string(),
                "claude:corp-account-b".to_string(),
            ]),
            history_exposed_repositories: vec!["repo-company-a".to_string()],
            ..Default::default()
        };
        affinity.bind(
            "corp-account-a",
            Some("anthropic".to_string()),
            AccountLineageReason::Initial,
            1_000,
        );
        record.set_account_affinity(affinity);
        store.insert(&record).await.unwrap();

        // The daemon crashes: startup reconciliation parks the Live session
        // (Dormant, `interrupted`: NI-OD5).
        assert_eq!(
            store.mark_running_sessions_interrupted("2026-10-16T08:30:00Z").await.unwrap(),
            1
        );
        assert_eq!(
            store.get("corp-session").await.unwrap().unwrap().status,
            "interrupted"
        );

        // At resume time corp-account-b has far more headroom than
        // corp-account-a, and stateless selection would pick it.
        let mut limits = ah_credentials::InMemoryLimitSnapshots::new();
        let accounts = vec![
            claude_account("corp-account-a", 5, &mut limits),
            claude_account("corp-account-b", 95, &mut limits),
        ];
        let stateless = ah_credentials::select_assignments(
            &ah_credentials::candidates_with_live_counts(
                &accounts,
                &ah_credentials::LiveSessionCounts::new(),
                &limits,
            ),
            1,
            &ah_credentials::PolicyWeights::default(),
            &ah_credentials::RotationState::default(),
            &ah_credentials::AgentSoftware::Claude,
            chrono::Utc::now(),
        );
        assert_eq!(stateless[0].account_name, "corp-account-b");

        // Dormant -> Resuming: the persisted account is re-bound regardless.
        let binding = resume_session_account_affinity(
            &store,
            &events,
            ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
            "corp-session",
            &registry_of(&accounts),
            scored_fallback(&accounts, &limits),
            2_000,
        )
        .await
        .expect("resume");
        assert_eq!(binding.account, "corp-account-a");
        assert_eq!(binding.switched_from, None);
        assert_eq!(binding.account_switched_event, None);
        assert!(binding.transitioned_from_dormant);
        // The proxy is seeded with the persisted policy, not a fresh one.
        assert_eq!(
            binding.credential_seed,
            DynamicCredentialSeed {
                primary_account_name: "corp-account-a".to_string(),
                permitted_accounts: Some(vec![
                    "corp-account-a".to_string(),
                    "corp-account-b".to_string()
                ]),
            }
        );
        assert_eq!(
            store.get("corp-session").await.unwrap().unwrap().status,
            "resuming"
        );
        // Resuming -> Live.
        assert!(mark_resumed_session_live(&store, "corp-session").await.unwrap());
        let live = store.get("corp-session").await.unwrap().unwrap();
        assert_eq!(live.status, "running");
        assert_eq!(live.associated_account.as_deref(), Some("corp-account-a"));
        assert_eq!(live.account_lineage.len(), 1);
        assert!(events.read_after("corp-session", 0).await.unwrap().is_empty());

        // Negative control: the host crashes again and corp-account-a is
        // permanently deleted from the registry while the session is Dormant.
        // The healthiest remaining account (personal-account) is forbidden by
        // the session's repositories; the resume falls back to the permitted
        // corp-account-b and records the switch.
        store.mark_running_sessions_interrupted("2026-10-16T09:00:00Z").await.unwrap();
        let mut after_limits = ah_credentials::InMemoryLimitSnapshots::new();
        let after_deletion = vec![
            claude_account("personal-account", 100, &mut after_limits),
            claude_account("corp-account-b", 60, &mut after_limits),
        ];
        let binding = resume_session_account_affinity(
            &store,
            &events,
            ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
            "corp-session",
            &registry_of(&after_deletion),
            scored_fallback(&after_deletion, &after_limits),
            3_000,
        )
        .await
        .expect("fallback resume");
        assert_eq!(binding.account, "corp-account-b");
        assert_eq!(binding.switched_from.as_deref(), Some("corp-account-a"));
        let switched = binding.account_switched_event.clone().expect("switch recorded");
        assert_eq!(
            switched,
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                from_account: Some("corp-account-a".to_string()),
                to_account: "corp-account-b".to_string(),
                provider: Some("anthropic".to_string()),
                reason: AccountLineageReason::ResumeAccountUnavailable,
            }
        );
        // The durable log row is the REST contract's SessionAccountSwitched.
        let rows = events.read_after("corp-session", 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "session_account_switched");
        let payload: serde_json::Value =
            serde_json::from_str(rows[0].payload.as_deref().expect("payload")).unwrap();
        assert_eq!(payload["reason"], "resume_account_unavailable");
        assert_eq!(
            binding.credential_seed.primary_account_name,
            "corp-account-b"
        );
        assert!(mark_resumed_session_live(&store, "corp-session").await.unwrap());
        let switched_row = store.get("corp-session").await.unwrap().unwrap();
        assert_eq!(
            switched_row.associated_account.as_deref(),
            Some("corp-account-b")
        );
        assert_eq!(switched_row.account_lineage.len(), 2);
        assert_eq!(
            switched_row.account_lineage[1].reason,
            AccountLineageReason::ResumeAccountUnavailable
        );
        // The durable event log carries the switch, so a replay agrees.
        let durable = events
            .replay_account_lineage(
                ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
                "corp-session",
            )
            .await
            .unwrap();
        assert_eq!(durable.associated_account(), Some("corp-account-b"));

        // With no permitted account at all, the session stays Dormant.
        store.mark_running_sessions_interrupted("2026-10-16T10:00:00Z").await.unwrap();
        let mut personal_limits = ah_credentials::InMemoryLimitSnapshots::new();
        let only_personal = vec![claude_account(
            "personal-account",
            100,
            &mut personal_limits,
        )];
        let refused = resume_session_account_affinity(
            &store,
            &events,
            ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
            "corp-session",
            &registry_of(&only_personal),
            scored_fallback(&only_personal, &personal_limits),
            4_000,
        )
        .await
        .expect_err("no permitted account");
        assert!(matches!(
            refused,
            ResumeAccountError::NoPermittedAccount { .. }
        ));
        assert_eq!(
            store.get("corp-session").await.unwrap().unwrap().status,
            "interrupted"
        );
    }

    #[test]
    fn salvage_within_window_recover_past_it() {
        let window = Duration::from_secs(120);
        // Re-heartbeat within the window → salvage.
        assert_eq!(
            classify_salvage(Duration::from_secs(10), window),
            SalvageDisposition::Salvage
        );
        assert!(classify_salvage(Duration::from_secs(120), window).is_salvage());
        // Still silent past the window → recover via §8.
        assert_eq!(
            classify_salvage(Duration::from_secs(121), window),
            SalvageDisposition::Recover
        );
    }
}
