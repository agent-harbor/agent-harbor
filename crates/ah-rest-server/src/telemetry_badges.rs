// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The public telemetry badge service layer (`specs/Public-Telemetry-Badges.md`,
//! badge milestone M2): materializing a user's badge rollup and gating it by
//! their settings.
//!
//! - [`record_session_attribution`] writes the per-user ledger
//!   (`ah_local_db::BadgeLedgerStore`, which deduplicates across sessions,
//!   rebases and cherry-picks) at recording ingest: the recording routes
//!   (`crate::handlers::recording`, `append` and `/finalize`) hand it the
//!   attribution events of the frames they receive, and it records them for
//!   the session's owner and drops that owner's materialized rollup (§2,
//!   "Ledger timing"). A forge merge delivered after the session's frames
//!   therefore finds the request's row (`crate::badge_forge_webhook`) whether
//!   or not a rollup was computed since.
//! - [`user_badge_rollup`] returns the user's rollup for the current 5-minute
//!   bucket. The first read of a bucket replays the user's sessions (the
//!   sessions of the tasks they created) — their attributed commits and
//!   requests go through the same idempotent ledger writes, which keeps the
//!   sessions whose events never travel as recording frames (the server's
//!   own Git capture, events recorded before the ingest-time write) counted —
//!   computes the rollup at the bucket's start from the ledger and stores it
//!   in `badge_user_rollups`; every other read of that bucket under the same
//!   settings revision is served from the stored row, so repeated badge hits
//!   never replay events (§ "Rate Limiting & Pre-Computed Materialization").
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
    BadgeObservations, BadgeSessionInput, BadgeSessionRunState, PublicBadgeRollup, UserBadgeRollup,
    badge_rollup_bucket_start, compute_user_badge_rollup, ledger_observations, public_badge_rollup,
};
use ah_domain_types::telemetry_badge::{
    BadgeOrgExclusions, BadgeOrgInclusion, TelemetryBadgeConfig,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, BadgeOrgSettingsStore, BadgeSessionOwnership,
    BadgeUserRollupStore, Database, DatabaseBackend, MaterializedBadgeRollup,
    TelemetryBadgeConfigStore,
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
        // The same idempotent writes the recording ingest made
        // ([`record_session_attribution`]): a session whose events reached
        // the ledger then changes nothing here.
        let observer = BadgeObserver {
            user_id,
            org_id: &owned.org_id,
            exclusions: &exclusions,
        };
        record_observations(
            &ledger,
            &observer,
            &ledger_observations(&session_id, &events),
        )
        .await?;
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

/// Record `observations` in the ledger as `observer`'s: commits first, so a
/// request whose head is one of them is matched by the commit ledger as soon
/// as its row exists.
async fn record_observations(
    ledger: &BadgeLedgerStore<'_>,
    observer: &BadgeObserver<'_>,
    observations: &BadgeObservations,
) -> ah_local_db::Result<()> {
    for commit in &observations.commits {
        ledger.record_commit(observer, commit).await?;
    }
    for request in &observations.pull_requests {
        ledger.record_pull_request(observer, request).await?;
    }
    Ok(())
}

/// Where [`record_session_attribution`] reads and writes.
#[derive(Clone, Copy)]
pub struct BadgeIngest<'a> {
    /// The deployment's request database. The session's owner is read from
    /// its `sessions` and `tasks` rows, in the organization's signed tenant
    /// transaction where the database has one (the hosted plane).
    pub db: &'a Database,
    /// The pool the badge stores run on
    /// ([`crate::state::AppState::badge_store_pool`]): the badge service's
    /// own pool on the real-hosted plane, the deployment's database
    /// elsewhere.
    pub badge_pool: &'a sqlx::AnyPool,
    /// Whose sessions a task without a recorded creator is
    /// ([`BadgeOwner::for_principal`]).
    pub mode: DeploymentMode,
}

impl<'a> BadgeIngest<'a> {
    /// The ingest of the server whose state is `state`.
    pub fn of(state: &'a crate::state::AppState) -> Self {
        Self {
            db: state.db.as_ref(),
            badge_pool: state.badge_store_pool(),
            mode: state.config.deployment_mode,
        }
    }
}

/// What [`record_session_attribution`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeIngestOutcome {
    /// The events carry nothing the ledger records; nothing was read.
    NothingToRecord,
    /// The session belongs to no badge: it has no row or task, or (on a
    /// multi-tenant deployment) its task records no creator.
    NoOwner,
    /// The session's organization opted out of badges: the ingest records
    /// nothing of it (§2 "Ledger timing"; whether it should record it under
    /// the opted-out organization, as it does for a hidden one, is pending
    /// with the operator, badge milestone M3 Spec Changes).
    OptedOutOrganization,
    /// The observations were recorded in the owner's ledger and the owner's
    /// materialized rollup dropped.
    Recorded {
        /// Commit observations recorded.
        commits: usize,
        /// Request observations recorded.
        pull_requests: usize,
    },
}

/// Write the deduplication ledger at recording ingest
/// (`specs/Public-Telemetry-Badges.md` §2, "Ledger timing"): record the
/// commit and request attribution `events` of `session_id` (whose recording
/// the caller received in `org_id`'s tenant context) in its owner's ledger,
/// under the ledger's own rules, and drop the owner's materialized rollup so
/// the next badge read counts them.
///
/// The session's owner is the creator of its task, or on a single-user
/// installation the local owner for a task without one (§ "Who the user
/// is"), exactly as [`user_badge_rollup`] finds the owner's sessions. A
/// session of an organization that opted out of badges records nothing; one
/// of an organization the owner hid is recorded under it, and the rollup
/// leaves those rows out until the owner shows it again.
///
/// Every write is idempotent (§2, Commit and Request ledger rules), so a
/// retransmitted batch or the whole recording replayed at `/finalize`
/// changes no row a first ingest wrote, and the rollup the ledger gives is
/// the one a materialization-time replay of the same events gives. The
/// events are joined only within `events` (a patch id or message digest is
/// matched to its commit by [`ledger_observations`]), so a caller that hands
/// over one batch at a time also hands over the whole recording once
/// (`/finalize`), which fills in what a batch boundary separated.
///
/// The events are validated as the derivations validate them: a frame
/// attributed to another session or carrying anything but digests is
/// dropped. Nothing names a repository but its blinded fingerprints, which
/// stay in the ledger.
pub async fn record_session_attribution(
    ingest: BadgeIngest<'_>,
    org_id: &str,
    session_id: &str,
    events: &[SessionEvent],
) -> anyhow::Result<BadgeIngestOutcome> {
    let observations = ledger_observations(session_id, events);
    if observations.commits.is_empty() && observations.pull_requests.is_empty() {
        return Ok(BadgeIngestOutcome::NothingToRecord);
    }
    let Some(ownership) = session_ownership(ingest.db, org_id, session_id).await? else {
        return Ok(BadgeIngestOutcome::NoOwner);
    };
    let Some(owner) =
        BadgeOwner::for_principal(ingest.mode, ownership.created_by_user_id.as_deref())
    else {
        return Ok(BadgeIngestOutcome::NoOwner);
    };
    let user_id = owner.user_id.as_str();
    let config = TelemetryBadgeConfigStore::new(ingest.badge_pool).get(user_id).await?.config;
    let opted_out = BadgeOrgSettingsStore::new(ingest.badge_pool).opted_out_org_ids().await?;
    if opted_out.contains(&ownership.org_id) {
        return Ok(BadgeIngestOutcome::OptedOutOrganization);
    }
    // A session of an organization the owner hid is recorded under that
    // organization: the rollup leaves its rows out while it stays hidden and
    // counts them once the owner shows it again. Its uploaded frames are not
    // in the stored session events the materialization replays, so skipping
    // them here would lose them for good. The observer takes no row over
    // from another organization (`BadgeObserver`).
    let exclusions = org_exclusions(&opted_out, &config);
    let observer = BadgeObserver {
        user_id,
        org_id: &ownership.org_id,
        exclusions: &exclusions,
    };
    record_observations(
        &BadgeLedgerStore::new(ingest.badge_pool),
        &observer,
        &observations,
    )
    .await?;
    // The rollup stored before these writes is dropped. A computation that
    // read the ledger before them and stores its rollup after this delete
    // serves that rollup until its 5-minute bucket ends, as it would any
    // event that arrived during the bucket; the next bucket reads the ledger
    // again.
    BadgeUserRollupStore::new(ingest.badge_pool).invalidate(user_id).await?;
    Ok(BadgeIngestOutcome::Recorded {
        commits: observations.commits.len(),
        pull_requests: observations.pull_requests.len(),
    })
}

/// The organization of `session_id` and its task's creator, read in
/// `org_id`'s signed tenant transaction; on a PostgreSQL database without a
/// tenant transaction context (a single-database deployment), on its pool,
/// as [`BadgeLedgerStore::owned_sessions`] reads them.
async fn session_ownership(
    db: &Database,
    org_id: &str,
    session_id: &str,
) -> anyhow::Result<Option<BadgeSessionOwnership>> {
    if db.backend() == DatabaseBackend::Postgres && !db.has_tenant_transaction_context() {
        let mut conn = db.pool().acquire().await?;
        return Ok(BadgeLedgerStore::session_owner_on(&mut conn, session_id).await?);
    }
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let ownership = BadgeLedgerStore::session_owner_on(tx.as_mut(), session_id).await?;
    tx.commit().await?;
    Ok(ownership)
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
