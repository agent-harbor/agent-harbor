// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Refresh orchestration for a stored Codex account (CXR M2).
//!
//! Decides whether a refresh is due, performs the `refresh_token` grant, and
//! commits the outcome through the custody record's write-ahead path
//! ([`crate::codex_account`]). Specified in `specs/Codex-OAuth-Refresh.md`
//! § Refresh Algorithm, § Error Handling and § Single Refresher.
//!
//! Three rules shape every branch:
//!
//! - **No replay.** A refresh token the server has rejected, or that is in doubt,
//!   is never sent again. The record moves to `NeedsReauth` or `Suspect` and the
//!   next call returns without touching the network.
//! - **Commit only what was validated.** Tokens change only after the response
//!   passes [`crate::codex_oauth::validate_refresh_response`]. A response that
//!   fails validation marks the family suspect, because the server may already
//!   have spent the token.
//! - **Only the authorised refresher calls the network.** Replicas get
//!   [`crate::codex_account::CodexRecordError::NotAuthorisedRefresher`].

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use thiserror::Error;

use crate::codex_account::{
    CodexAccountRecord, CodexAccountState, CodexRecordError, CodexRecordStore, PendingOutcome,
};
use crate::codex_oauth::{
    CodexOAuthError, TokenEndpoint, ValidatedRefresh, post_refresh_grant, validate_refresh_response,
};

/// Proactive-refresh lead window (spec O4: 30 minutes, against Codex's 5-minute floor).
pub const DEFAULT_LEAD: ChronoDuration = ChronoDuration::minutes(30);
/// Refresh regardless of expiry once `last_refresh` is this old (Codex's 8-day rule).
pub const DEFAULT_FLOOR: ChronoDuration = ChronoDuration::days(8);

/// When a refresh is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshPolicy {
    pub lead: ChronoDuration,
    pub floor: ChronoDuration,
}

impl Default for RefreshPolicy {
    fn default() -> Self {
        Self {
            lead: DEFAULT_LEAD,
            floor: DEFAULT_FLOOR,
        }
    }
}

/// What a refresh call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// The access token was fresh; nothing was sent.
    Fresh { generation: u64 },
    /// Tokens were rotated and committed.
    Refreshed { generation: u64 },
    /// The refresh token is dead; the record is `NeedsReauth`.
    NeedsReauth { generation: u64 },
    /// The family is in doubt; the record is `Suspect`.
    Suspect { generation: u64 },
    /// A pending record from an earlier crash was applied before anything else.
    RecoveredPending { generation: u64 },
}

#[derive(Debug, Error)]
pub enum CodexRefreshError {
    #[error(transparent)]
    Store(#[from] CodexRecordError),
    /// A transient failure. Nothing was committed; retry later.
    #[error(transparent)]
    Transient(CodexOAuthError),
    /// A failure that must stop automatic refresh. Nothing was committed here.
    #[error(transparent)]
    OAuth(CodexOAuthError),
}

/// Refreshes the account if it is due (or `force`), then returns what happened.
pub async fn refresh_account(
    store: &CodexRecordStore,
    http: &reqwest::Client,
    endpoint: &TokenEndpoint,
    account: &str,
    now: DateTime<Utc>,
    policy: RefreshPolicy,
    force: bool,
) -> Result<RefreshOutcome, CodexRefreshError> {
    let recovered = store.recover_pending(account)?;
    let current = store
        .load(account)?
        .ok_or_else(|| CodexRecordError::NotFound(account.to_string()))?;
    if !store.is_authorised_refresher(&current) {
        return Err(CodexRecordError::NotAuthorisedRefresher {
            account: account.to_string(),
            host: store.host().to_string(),
        }
        .into());
    }
    let generation = current.generation;

    // A dead or doubtful family never goes back to the network.
    match current.state {
        CodexAccountState::NeedsReauth => return Ok(RefreshOutcome::NeedsReauth { generation }),
        CodexAccountState::Suspect => return Ok(RefreshOutcome::Suspect { generation }),
        CodexAccountState::Healthy | CodexAccountState::Expiring => {}
    }

    if !is_due(&current, now, policy, force) {
        return Ok(match recovered {
            PendingOutcome::Applied(g) => RefreshOutcome::RecoveredPending { generation: g },
            _ => RefreshOutcome::Fresh { generation },
        });
    }

    let response = match post_refresh_grant(http, endpoint, &current.tokens.refresh_token).await {
        Ok(response) => response,
        Err(CodexOAuthError::Rejected(_)) => {
            let next = with_state(&current, CodexAccountState::NeedsReauth);
            let committed = store.commit(account, generation, next)?;
            return Ok(RefreshOutcome::NeedsReauth {
                generation: committed.generation,
            });
        }
        Err(CodexOAuthError::Reused) => {
            let next = with_state(&current, CodexAccountState::Suspect);
            let committed = store.commit(account, generation, next)?;
            return Ok(RefreshOutcome::Suspect {
                generation: committed.generation,
            });
        }
        Err(e) if e.is_transient() => return Err(CodexRefreshError::Transient(e)),
        Err(e) => return Err(CodexRefreshError::OAuth(e)),
    };

    // The server answered, so the refresh token may already be spent. Anything
    // that fails validation is a suspect family, not a retryable error.
    let validated = match validate_refresh_response(response, &current.account_id, now) {
        Ok(v) => v,
        Err(e) => {
            let next = with_state(&current, CodexAccountState::Suspect);
            store.commit(account, generation, next)?;
            return Err(CodexRefreshError::OAuth(e));
        }
    };

    let next = apply_refresh(&current, validated, now);
    let suspect = next.state == CodexAccountState::Suspect;
    store.stage_pending(account, generation, next)?;
    match store.recover_pending(account)? {
        PendingOutcome::Applied(g) if suspect => Ok(RefreshOutcome::Suspect { generation: g }),
        PendingOutcome::Applied(g) => Ok(RefreshOutcome::Refreshed { generation: g }),
        // Cannot happen while the caller holds the account: we staged on this
        // generation and nothing else may commit in between.
        PendingOutcome::Discarded | PendingOutcome::None => Err(CodexRefreshError::Store(
            CodexRecordError::Corrupt(account.to_string()),
        )),
    }
}

/// Whether a refresh is due: forced, the access token is inside the lead window
/// (or its expiry is unknown), or the record is past the floor age.
pub fn is_due(
    record: &CodexAccountRecord,
    now: DateTime<Utc>,
    policy: RefreshPolicy,
    force: bool,
) -> bool {
    if force {
        return true;
    }
    let expiring = match record.access_expires_at {
        Some(expires) => expires - policy.lead <= now,
        None => true,
    };
    expiring || now - record.last_refresh >= policy.floor
}

fn with_state(current: &CodexAccountRecord, state: CodexAccountState) -> CodexAccountRecord {
    let mut next = current.clone();
    next.state = state;
    next
}

/// Builds the next record from a validated response. A response without a
/// rotated refresh token keeps the old one but marks the family suspect, because
/// rotation is the contract and its absence is unexpected.
fn apply_refresh(
    current: &CodexAccountRecord,
    validated: ValidatedRefresh,
    now: DateTime<Utc>,
) -> CodexAccountRecord {
    let mut next = current.clone();
    next.tokens.access_token = validated.access_token;
    if let Some(id_token) = validated.id_token {
        next.tokens.id_token = id_token;
    }
    next.access_expires_at = validated.access_expires_at;
    next.last_refresh = now;
    match validated.refresh_token {
        Some(rotated) => {
            next.tokens.refresh_token = rotated;
            next.state = CodexAccountState::Healthy;
        }
        None => next.state = CodexAccountState::Suspect,
    }
    if let Some(claims) = validated.id_claims {
        if claims.plan.is_some() {
            next.plan = claims.plan;
            next.entitlement_checked_at = Some(claims.issued_at.unwrap_or(now));
        }
    }
    next
}
