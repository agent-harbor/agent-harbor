// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The public telemetry badge service layer (`specs/Public-Telemetry-Badges.md`,
//! badge milestone M2): materializing a user's badge rollup and gating it by
//! their settings.
//!
//! - [`user_badge_rollup`] returns the user's rollup for the current 5-minute
//!   bucket. The first read of a bucket replays the user's sessions (the
//!   sessions of the tasks they created), records their attributed commits
//!   and requests in the per-user ledger (`ah_local_db::BadgeLedgerStore`,
//!   which deduplicates across sessions, rebases and cherry-picks), computes
//!   the rollup at the bucket's start and stores it in `badge_user_rollups`;
//!   every other read of that bucket under the same settings revision is
//!   served from the stored row, so repeated badge hits never replay events
//!   (§ "Rate Limiting & Pre-Computed Materialization").
//! - [`public_user_badge_rollup`] applies the default-off gate and the
//!   per-category redaction (§ "Privacy & Redaction Rules").
//! - [`save_telemetry_badge_config`] is what `PUT
//!   /api/v1/user/telemetry-badge-config` (badge milestone M4) calls: it saves
//!   the settings and drops the materialized rollup in one transaction, so
//!   the next read is recomputed under the new settings immediately.
//!
//! No endpoint is mounted here; the handlers that serve these values belong
//! to badge milestone M4. Fingerprints stay inside the ledger and the
//! computation: the rollup carries aggregates only.

use crate::models::SessionStore;
use ah_analytics::{
    BadgeSessionInput, BadgeSessionRunState, PublicBadgeRollup, UserBadgeRollup,
    badge_rollup_bucket_start, compute_user_badge_rollup, ledger_observations, public_badge_rollup,
};
use ah_domain_types::telemetry_badge::TelemetryBadgeConfig;
use ah_local_db::{
    BadgeLedgerStore, BadgeUserRollupStore, Database, MaterializedBadgeRollup,
    TelemetryBadgeConfigStore,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};

/// How a session's status counts toward the badge's runs ("Completed +
/// active"): a session still in progress is active, one that ended with the
/// `Completed` verdict is completed, and one that ended any other way
/// (failed, cancelled, stopped, or with no verdict) is not a run.
pub fn run_state_of(status: &SessionStatus) -> BadgeSessionRunState {
    match status {
        SessionStatus::Completed => BadgeSessionRunState::Completed,
        status if status.is_terminal() => BadgeSessionRunState::Unsuccessful,
        _ => BadgeSessionRunState::Active,
    }
}

/// `user_id`'s badge rollup for the bucket containing `now` (Unix seconds),
/// materialized at most once per bucket and settings revision.
pub async fn user_badge_rollup(
    db: &Database,
    sessions: &dyn SessionStore,
    user_id: &str,
    now: u64,
) -> anyhow::Result<UserBadgeRollup> {
    let revision = TelemetryBadgeConfigStore::new(db.pool()).get(user_id).await?.revision;
    let bucket = badge_rollup_bucket_start(now);
    let rollups = BadgeUserRollupStore::new(db.pool());
    if let Some(stored) = rollups.get(user_id).await? {
        if stored.bucket_start == bucket && stored.config_revision == revision {
            match serde_json::from_str(&stored.rollup) {
                Ok(rollup) => return Ok(rollup),
                // A row an older build wrote in another shape: recompute it.
                Err(error) => tracing::warn!(
                    %error,
                    "materialized badge rollup does not parse; recomputing"
                ),
            }
        }
    }
    let rollup = materialize(db, sessions, user_id, bucket).await?;
    rollups
        .put(
            user_id,
            &MaterializedBadgeRollup {
                bucket_start: bucket,
                config_revision: revision,
                rollup: serde_json::to_string(&rollup)?,
            },
        )
        .await?;
    Ok(rollup)
}

/// Replay the user's sessions into the ledger and compute the rollup at
/// `evaluated_at`.
async fn materialize(
    db: &Database,
    sessions: &dyn SessionStore,
    user_id: &str,
    evaluated_at: u64,
) -> anyhow::Result<UserBadgeRollup> {
    let ledger = BadgeLedgerStore::new(db.pool());
    let mut replayed: Vec<(
        String,
        Option<&'static str>,
        BadgeSessionRunState,
        Vec<SessionEvent>,
    )> = Vec::new();
    for session_id in ledger.user_session_ids(user_id).await? {
        let Some(session) = sessions.get_session(&session_id).await? else {
            continue;
        };
        let events = sessions.get_session_events(&session_id).await?;
        let observations = ledger_observations(&session_id, &events);
        for commit in &observations.commits {
            ledger.record_commit(user_id, commit).await?;
        }
        for request in &observations.pull_requests {
            ledger.record_pull_request(user_id, request).await?;
        }
        replayed.push((
            session_id,
            Some(session.session.agent.agent.software.display_name()),
            run_state_of(&session.session.status),
            events,
        ));
    }
    let inputs: Vec<BadgeSessionInput<'_>> = replayed
        .iter()
        .map(
            |(session_id, family, run_state, events)| BadgeSessionInput {
                session_id,
                agent_family: *family,
                run_state: *run_state,
                events,
            },
        )
        .collect();
    let commits = ledger.commits(user_id).await?;
    let requests = ledger.pull_requests(user_id).await?;
    Ok(compute_user_badge_rollup(
        &inputs,
        &commits,
        &requests,
        evaluated_at,
    ))
}

/// What `user_id`'s public badge may show at `now`: `None` while the badge is
/// disabled (the default), otherwise the rollup with every category the user
/// did not opt into removed. A disabled badge computes nothing.
pub async fn public_user_badge_rollup(
    db: &Database,
    sessions: &dyn SessionStore,
    user_id: &str,
    now: u64,
) -> anyhow::Result<Option<PublicBadgeRollup>> {
    let config = TelemetryBadgeConfigStore::new(db.pool()).get(user_id).await?.config;
    if !config.enabled {
        return Ok(None);
    }
    let rollup = user_badge_rollup(db, sessions, user_id, now).await?;
    Ok(public_badge_rollup(&config, &rollup))
}

/// Save `user_id`'s badge settings and invalidate their materialized rollup
/// (one transaction). Returns the new settings revision. A handle another
/// user holds is refused with `ah_local_db::Error::Conflict`.
pub async fn save_telemetry_badge_config(
    db: &Database,
    user_id: &str,
    config: &TelemetryBadgeConfig,
) -> ah_local_db::Result<i64> {
    TelemetryBadgeConfigStore::new(db.pool()).save(user_id, config).await
}
