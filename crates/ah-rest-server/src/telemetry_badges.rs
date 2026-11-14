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
//! - [`save_org_badge_opt_out`] is what an organization administrator's
//!   opt-out (badge milestone M4) calls: it records the setting and drops
//!   every materialized rollup in one transaction.
//! - [`badge_org_inclusions`] is the list of organizations a user's badge
//!   settings show, each with whether it feeds the badge.
//!
//! **Whose badge.** A badge belongs to a [`BadgeOwner`]: a user, whose
//! sessions are those of the tasks they created, in every organization they
//! ran in (§ "Badge Scope Across Organizations") except those that opted out
//! and those the user hid. On a single-user installation the local owner —
//! the deployment owner the CLI and WebUI are signed in as
//! ([`crate::handlers::executor_enrollment::owner_principal`]) — also owns
//! the sessions of tasks with no recorded creator (§ "Who the user is").
//!
//! No endpoint is mounted here; the handlers that serve these values belong
//! to badge milestone M4. Fingerprints stay inside the ledger and the
//! computation: the rollup carries aggregates only.

use crate::DeploymentMode;
use crate::handlers::executor_enrollment::{SINGLE_USER_PRINCIPAL_ID, owner_principal};
use crate::models::SessionStore;
use ah_analytics::{
    BadgeSessionInput, BadgeSessionRunState, PublicBadgeRollup, UserBadgeRollup,
    badge_rollup_bucket_start, compute_user_badge_rollup, ledger_observations, public_badge_rollup,
};
use ah_domain_types::telemetry_badge::{
    BadgeOrgExclusions, BadgeOrgInclusion, TelemetryBadgeConfig,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, BadgeOrgSettingsStore, BadgeUserRollupStore, Database,
    MaterializedBadgeRollup, TelemetryBadgeConfigStore,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};

/// The owner of a badge (`specs/Public-Telemetry-Badges.md` §2, "Who the user
/// is").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeOwner {
    /// The user the badge, its settings and its ledger are keyed by.
    pub user_id: String,
    /// Whether the sessions of tasks with no recorded creator are this
    /// user's too: true only for the local owner of a single-user
    /// installation.
    pub owns_unattributed_sessions: bool,
}

impl BadgeOwner {
    /// The badge of `user_id` on a deployment in `mode`. On a single-user
    /// installation the deployment owner ([`SINGLE_USER_PRINCIPAL_ID`]) is the
    /// local owner and also owns the unattributed sessions; every other user,
    /// and every user of a multi-tenant deployment, owns only the sessions of
    /// the tasks they created.
    pub fn for_user(mode: DeploymentMode, user_id: &str) -> Self {
        Self {
            user_id: user_id.to_string(),
            owns_unattributed_sessions: matches!(mode, DeploymentMode::SingleUser)
                && user_id == SINGLE_USER_PRINCIPAL_ID,
        }
    }

    /// The badge of the principal a request is signed in as: its user id, or,
    /// on a single-user installation where the principal names none (the
    /// WebUI sign-in, the shared API key), the deployment owner — the same
    /// rule self-enrollment and the API-key session exchange apply
    /// ([`owner_principal`]). `None` for a multi-tenant request without a
    /// user.
    pub fn for_principal(mode: DeploymentMode, principal_user_id: Option<&str>) -> Option<Self> {
        owner_principal(mode, principal_user_id).map(|user_id| Self::for_user(mode, &user_id))
    }
}

/// The organizations whose sessions do not feed a badge: `opted_out`, and
/// those the badge owner hid in `config`.
fn org_exclusions(opted_out: &[String], config: &TelemetryBadgeConfig) -> BadgeOrgExclusions {
    let hidden = config.normalized_hidden_org_ids();
    BadgeOrgExclusions::new(
        opted_out.iter().map(String::as_str),
        hidden.iter().map(String::as_str),
    )
}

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

/// `owner`'s badge rollup for the bucket containing `now` (Unix seconds),
/// materialized at most once per bucket and settings revision.
pub async fn user_badge_rollup(
    db: &Database,
    sessions: &dyn SessionStore,
    owner: &BadgeOwner,
    now: u64,
) -> anyhow::Result<UserBadgeRollup> {
    let user_id = owner.user_id.as_str();
    let stored_config = TelemetryBadgeConfigStore::new(db.pool()).get(user_id).await?;
    let revision = stored_config.revision;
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
    let org_settings = BadgeOrgSettingsStore::new(db.pool());
    let opted_out = org_settings.opted_out_org_ids().await?;
    let rollup = materialize(
        db,
        sessions,
        owner,
        &stored_config.config,
        &opted_out,
        bucket,
    )
    .await?;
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
    // An organization's opt-out change deletes every materialized rollup in
    // its own transaction (`BadgeOrgSettingsStore::save`), but one that
    // committed while this rollup was being computed ran its delete before
    // the `put` above stored a rollup computed under the old setting. The
    // settings revision catches the user's own saves; nothing records an
    // opt-out on the row, so read the opt-outs again and drop the row when
    // they moved. Any change committed after this read deletes the row
    // itself, so the stale rollup cannot outlive the change.
    if org_settings.opted_out_org_ids().await? != opted_out {
        rollups.invalidate(user_id).await?;
    }
    Ok(rollup)
}

/// Replay the owner's sessions of the organizations that feed their badge
/// into the ledger, and compute the rollup at `evaluated_at` from those
/// sessions and the ledger rows counted under a feeding organization.
async fn materialize(
    db: &Database,
    sessions: &dyn SessionStore,
    owner: &BadgeOwner,
    config: &TelemetryBadgeConfig,
    opted_out: &[String],
    evaluated_at: u64,
) -> anyhow::Result<UserBadgeRollup> {
    let user_id = owner.user_id.as_str();
    let exclusions = org_exclusions(opted_out, config);
    let ledger = BadgeLedgerStore::new(db.pool());
    let mut replayed: Vec<(
        String,
        Option<&'static str>,
        BadgeSessionRunState,
        Vec<SessionEvent>,
    )> = Vec::new();
    for owned in ledger.owned_sessions(user_id, owner.owns_unattributed_sessions).await? {
        // A session of an organization that opted out, or that the owner
        // hid, feeds nothing: not its tokens or runs, not the ledger.
        if !exclusions.feeds(Some(&owned.org_id)) {
            continue;
        }
        let session_id = owned.session_id;
        let Some(session) = sessions.get_session(&session_id).await? else {
            continue;
        };
        let events = sessions.get_session_events(&session_id).await?;
        let observations = ledger_observations(&session_id, &events);
        let observer = BadgeObserver {
            user_id,
            org_id: &owned.org_id,
            exclusions: &exclusions,
        };
        for commit in &observations.commits {
            ledger.record_commit(&observer, commit).await?;
        }
        for request in &observations.pull_requests {
            ledger.record_pull_request(&observer, request).await?;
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
    // Rows counted under an organization that no longer feeds the badge (or
    // under none) are left out; a feeding organization's session that
    // observed the same commit or request took the row over above.
    let mut commits = ledger.commits(user_id).await?;
    commits.retain(|commit| exclusions.feeds(commit.org_id.as_deref()));
    let mut requests = ledger.pull_requests(user_id).await?;
    // With `require_forge_verified_commits` only the requests a forge webhook
    // confirmed merged count (`crate::badge_forge_webhook`).
    requests.retain(|request| {
        exclusions.feeds(request.org_id.as_deref()) && config.counts_pull_request(request)
    });
    Ok(compute_user_badge_rollup(
        &inputs,
        &commits,
        &requests,
        evaluated_at,
    ))
}

/// What `owner`'s public badge may show at `now`: `None` while the badge is
/// disabled (the default), otherwise the rollup with every category the user
/// did not opt into removed. A disabled badge computes nothing.
pub async fn public_user_badge_rollup(
    db: &Database,
    sessions: &dyn SessionStore,
    owner: &BadgeOwner,
    now: u64,
) -> anyhow::Result<Option<PublicBadgeRollup>> {
    let config = TelemetryBadgeConfigStore::new(db.pool()).get(&owner.user_id).await?.config;
    if !config.enabled {
        return Ok(None);
    }
    let rollup = user_badge_rollup(db, sessions, owner, now).await?;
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

/// Set whether `org_id` opts out of badges (none of its sessions then feeds
/// any user's badge) and invalidate every materialized rollup, in one
/// transaction. Authorizing the caller as an administrator of `org_id` is the
/// endpoint's (badge milestone M4).
pub async fn save_org_badge_opt_out(
    db: &Database,
    org_id: &str,
    opted_out: bool,
) -> ah_local_db::Result<()> {
    BadgeOrgSettingsStore::new(db.pool()).save(org_id, opted_out).await
}

/// The organizations `owner`'s badge settings list (§ "Badge Scope Across
/// Organizations"): every organization the owner's sessions ran in or their
/// ledger counts under, and every organization they hid, each with whether it
/// opted out and whether the owner hid it. Private to the owner: organization
/// ids never reach a public output.
pub async fn badge_org_inclusions(
    db: &Database,
    owner: &BadgeOwner,
) -> anyhow::Result<Vec<BadgeOrgInclusion>> {
    let config = TelemetryBadgeConfigStore::new(db.pool()).get(&owner.user_id).await?.config;
    let hidden = config.normalized_hidden_org_ids();
    let opted_out = BadgeOrgSettingsStore::new(db.pool()).opted_out_org_ids().await?;
    let mut orgs: std::collections::BTreeSet<String> = BadgeLedgerStore::new(db.pool())
        .owner_org_ids(&owner.user_id, owner.owns_unattributed_sessions)
        .await?
        .into_iter()
        .collect();
    orgs.extend(hidden.iter().cloned());
    Ok(orgs
        .into_iter()
        .map(|org_id| BadgeOrgInclusion {
            opted_out: opted_out.contains(&org_id),
            hidden: hidden.contains(&org_id),
            org_id,
        })
        .collect())
}
