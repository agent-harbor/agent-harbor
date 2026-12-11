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
//!   per-category redaction (§ "Privacy & Redaction Rules");
//!   [`public_badge_for_handle`] does the same for the public endpoints,
//!   from a handle.
//! - [`save_telemetry_badge_config_on`] is what `PUT
//!   /api/v1/user/telemetry-badge-config` calls: it saves the settings and
//!   drops the materialized rollup in one transaction, so the next read is
//!   recomputed under the new settings immediately.
//! - [`save_org_badge_opt_out_on`] is what an organization administrator's
//!   opt-out (`PUT /api/v1/org/telemetry-badge-settings`) calls: it records
//!   the setting and drops every materialized rollup in one transaction.
//! - [`badge_org_inclusions_on`] is the list of organizations a user's badge
//!   settings show, each with whether it feeds the badge.
//!
//! **Where it reads.** A [`BadgeService`] names the request database, the
//! pool of the badge relations and the session store. On a single-database
//! deployment the badge relations live in the one database. On the
//! real-hosted plane they are class B (`specs/Hosted-Tenant-Isolation.md`),
//! reached only through the badge service pool, and a user's sessions are
//! read per organization in that organization's signed request transaction
//! (the badge role holds nothing on `sessions`, `tasks` or their events). The
//! organizations read are those the owner is a member of, those of the
//! owner's badge projection (`ah_local_db::BadgeOwnerOrgStore`: every
//! organization the owner had a session in while a member, kept after they
//! leave) and those their ledger names ([`HostedOwnerOrgs`]).
//!
//! **Whose badge.** A badge belongs to a [`BadgeOwner`]: a user, whose
//! sessions are those of the tasks they created, in every organization they
//! ran in (§ "Badge Scope Across Organizations") except those that opted out
//! and those the user hid. On a single-user installation the local owner —
//! the deployment owner the CLI and WebUI are signed in as
//! ([`crate::handlers::executor_enrollment::owner_principal`]) — also owns
//! the sessions of tasks with no recorded creator (§ "Who the user is").
//!
//! The endpoints are `crate::handlers::badges`, the renderer
//! `crate::telemetry_badge_svg`. Fingerprints stay inside the ledger and the
//! computation: the rollup carries aggregates only.

use crate::DeploymentMode;
use crate::handlers::executor_enrollment::{SINGLE_USER_PRINCIPAL_ID, owner_principal};
use crate::models::SessionStore;
use ah_analytics::{
    BadgeObservations, BadgeSessionInput, BadgeSessionRunState, PublicBadgeRollup, UserBadgeRollup,
    badge_rollup_bucket_start, compute_user_badge_rollup, ledger_observations, public_badge_rollup,
};
use ah_domain_types::telemetry_badge::{
    BadgeOrgExclusions, BadgeOrgInclusion, BadgePullRequestAction, BadgeTheme, BadgeWindow,
    TelemetryBadgeConfig, normalize_badge_handle,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeObserver, BadgeOrgSettingsStore, BadgeOwnerOrgStore,
    BadgeSessionOwnership, BadgeUserRollupStore, Database, DatabaseBackend,
    MaterializedBadgeRollup, StoredTelemetryBadgeConfig, TelemetryBadgeConfigStore,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use std::collections::BTreeSet;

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

/// Where the badge service reads and writes: the deployment's request
/// database (`sessions`, `tasks` and their events), the pool the badge
/// relations are reached through, and the session store.
#[derive(Clone, Copy)]
pub struct BadgeService<'a> {
    /// The deployment's request database. On the real-hosted plane its
    /// connections are the request login, which reads a user's sessions one
    /// organization at a time in that organization's signed transaction.
    pub db: &'a Database,
    /// The pool the badge stores run on
    /// ([`crate::state::AppState::badge_store_pool`]): the badge service's
    /// own pool on the real-hosted plane, the deployment's database
    /// elsewhere.
    pub badge_pool: &'a sqlx::AnyPool,
    /// The session store a single-database deployment reads its sessions'
    /// status, agent and events through.
    pub sessions: &'a dyn SessionStore,
}

impl<'a> BadgeService<'a> {
    /// The badge service of the server whose state is `state`.
    pub fn of(state: &'a crate::state::AppState) -> Self {
        Self {
            db: state.db.as_ref(),
            badge_pool: state.badge_store_pool(),
            sessions: state.session_store.as_ref(),
        }
    }

    /// A single-database deployment's badge service: the badge relations
    /// live in `db` itself.
    pub fn local(db: &'a Database, sessions: &'a dyn SessionStore) -> Self {
        Self {
            db,
            badge_pool: db.pool(),
            sessions,
        }
    }

    /// Whether the request database is the real-hosted plane's: PostgreSQL
    /// whose request connections reach tenant rows only inside a signed
    /// organization transaction.
    fn hosted(&self) -> bool {
        self.db.backend() == DatabaseBackend::Postgres && self.db.has_tenant_transaction_context()
    }
}

/// A materialized rollup and what it was computed under.
#[derive(Debug, Clone, PartialEq)]
pub struct BadgeRollupView {
    /// The unredacted rollup, evaluated at [`Self::bucket_start`].
    pub rollup: UserBadgeRollup,
    /// The owner's settings and their revision, as read for this rollup.
    pub config: StoredTelemetryBadgeConfig,
    /// The 5-minute bucket the rollup was evaluated at.
    pub bucket_start: u64,
}

/// `owner`'s badge rollup for the bucket containing `now` (Unix seconds),
/// materialized at most once per bucket and settings revision.
pub async fn user_badge_rollup(
    db: &Database,
    sessions: &dyn SessionStore,
    owner: &BadgeOwner,
    now: u64,
) -> anyhow::Result<UserBadgeRollup> {
    Ok(badge_rollup(BadgeService::local(db, sessions), owner, now).await?.rollup)
}

/// `owner`'s badge rollup for the bucket containing `now` (Unix seconds),
/// with the settings it was computed under: the stored row when its bucket
/// and settings revision match, else computed and stored (§ "Rate Limiting
/// & Pre-Computed Materialization").
pub async fn badge_rollup(
    service: BadgeService<'_>,
    owner: &BadgeOwner,
    now: u64,
) -> anyhow::Result<BadgeRollupView> {
    let user_id = owner.user_id.as_str();
    let stored_config = TelemetryBadgeConfigStore::new(service.badge_pool).get(user_id).await?;
    let revision = stored_config.revision;
    let bucket = badge_rollup_bucket_start(now);
    let rollups = BadgeUserRollupStore::new(service.badge_pool);
    if let Some(stored) = rollups.get(user_id).await? {
        if stored.bucket_start == bucket && stored.config_revision == revision {
            match serde_json::from_str(&stored.rollup) {
                Ok(rollup) => {
                    return Ok(BadgeRollupView {
                        rollup,
                        config: stored_config,
                        bucket_start: bucket,
                    });
                }
                // A row an older build wrote in another shape: recompute it.
                Err(error) => tracing::warn!(
                    %error,
                    "materialized badge rollup does not parse; recomputing"
                ),
            }
        }
    }
    let org_settings = BadgeOrgSettingsStore::new(service.badge_pool);
    let configs = TelemetryBadgeConfigStore::new(service.badge_pool);
    let mut config = stored_config;
    let mut opted_out = org_settings.opted_out_org_ids().await?;
    for _ in 0..MATERIALIZATION_ATTEMPTS {
        let rollup = materialize(service, owner, &config.config, &opted_out, bucket).await?;
        rollups
            .put(
                user_id,
                &MaterializedBadgeRollup {
                    bucket_start: bucket,
                    config_revision: config.revision,
                    rollup: serde_json::to_string(&rollup)?,
                },
            )
            .await?;
        // A policy change (an organization's opt-out, the owner's settings
        // with their hidden organizations) deletes the materialized rollups in
        // its own transaction. One that committed while this rollup was being
        // computed ran its delete before the `put` above stored a rollup
        // computed under the old policy. Read the policy again: when it moved,
        // drop the row and compute again under the new policy, and never
        // answer with this rollup, which a public cache could keep for its
        // whole lifetime (§ "Badge Scope Across Organizations"). Any change
        // committed after this read deletes the row itself, so a rollup that
        // passes the check is current when it is served.
        let now_opted_out = org_settings.opted_out_org_ids().await?;
        let now_config = configs.get(user_id).await?;
        if now_opted_out == opted_out && now_config.revision == config.revision {
            return Ok(BadgeRollupView {
                rollup,
                config,
                bucket_start: bucket,
            });
        }
        rollups.invalidate(user_id).await?;
        tracing::debug!("badge policy changed during materialization; recomputing");
        opted_out = now_opted_out;
        config = now_config;
    }
    // The policy kept moving under every attempt. Answering with any of the
    // computed rollups could serve numbers an organization or the owner has
    // withdrawn, so answer nothing.
    anyhow::bail!("badge policy changed during each of {MATERIALIZATION_ATTEMPTS} materializations")
}

/// How many times [`badge_rollup`] computes a rollup whose policy moved
/// before it gives up. Policy changes are administrator and owner actions,
/// so a second change landing during the recomputation is already rare.
const MATERIALIZATION_ATTEMPTS: usize = 3;

/// One of a badge owner's sessions, as the materialization replays it.
struct ReplayedSession {
    session_id: String,
    org_id: String,
    agent_family: Option<&'static str>,
    run_state: BadgeSessionRunState,
    events: Vec<SessionEvent>,
}

/// The sessions `owner` owns in the organizations `feeds` admits, with
/// their status, agent and events.
///
/// A single-database deployment lists them in one query and reads each
/// through the session store. On the real-hosted plane the badge service
/// role holds nothing on `sessions`, `tasks` or `session_events`, and the
/// request login sees one organization at a time: the owner's sessions are
/// listed per organization of [`HostedOwnerOrgs`] in that organization's
/// signed request transaction, and read there ([`hosted_owner_sessions`]).
async fn owner_sessions(
    service: BadgeService<'_>,
    owner: &BadgeOwner,
    feeds: &(dyn Fn(&str) -> bool + Sync),
) -> anyhow::Result<Vec<ReplayedSession>> {
    let user_id = owner.user_id.as_str();
    let mut replayed = Vec::new();
    if !service.hosted() {
        let ledger = BadgeLedgerStore::new(service.db.pool());
        for owned in ledger.owned_sessions(user_id, owner.owns_unattributed_sessions).await? {
            if !feeds(&owned.org_id) {
                continue;
            }
            // Read under the session's own organization: a multi-tenant
            // request store has no authority for an unscoped read. The row
            // was just listed as `owned.org_id`'s, so an unscoped cached
            // copy (single-user) is the same session.
            let Some(session) = service
                .sessions
                .get_session_for_tenant(&owned.session_id, &owned.org_id, true)
                .await?
            else {
                continue;
            };
            let events = service.sessions.get_session_events(&owned.session_id).await?;
            replayed.push(ReplayedSession {
                agent_family: Some(session.session.agent.agent.software.display_name()),
                run_state: run_state_of(&session.session.status),
                session_id: owned.session_id,
                org_id: owned.org_id,
                events,
            });
        }
        return Ok(replayed);
    }
    Ok(hosted_owner_sessions(service, owner, feeds).await?.0)
}

/// The organizations the hosted badge service reads a badge owner's
/// sessions in (§ "Badge Scope Across Organizations"): those the owner is
/// an active member of, those of the owner's badge projection (every
/// organization they had a session in while a member, kept after they
/// leave), and those their ledger rows name (§2 "Organization of a row"),
/// which stand in for the projection rows a migration on a converged hosted
/// database cannot seed.
#[derive(Debug, Clone, Default)]
struct HostedOwnerOrgs {
    /// The organizations `user_memberships` names now.
    members: BTreeSet<String>,
    /// The organizations of the owner's badge projection.
    projected: BTreeSet<String>,
    /// The organizations the owner's ledger rows and observations name.
    ledger: BTreeSet<String>,
}

impl HostedOwnerOrgs {
    /// Read `user_id`'s organizations: the memberships through the request
    /// database, the projection and the ledger on the badge pool.
    async fn read(service: BadgeService<'_>, user_id: &str) -> anyhow::Result<Self> {
        Ok(Self {
            members: member_org_ids(service.db, user_id).await?.into_iter().collect(),
            projected: BadgeOwnerOrgStore::new(service.badge_pool)
                .org_ids(user_id)
                .await?
                .into_iter()
                .collect(),
            ledger: BadgeLedgerStore::new(service.badge_pool)
                .ledger_org_ids(user_id)
                .await?
                .into_iter()
                .collect(),
        })
    }

    /// Every organization whose sessions the badge service reads.
    fn all(&self) -> BTreeSet<String> {
        let mut all = self.members.clone();
        all.extend(self.projected.iter().cloned());
        all.extend(self.ledger.iter().cloned());
        all
    }

    /// Whether `org_id` is one the owner is a member of and the projection
    /// does not hold yet: one whose sessions, if the owner has any there,
    /// must be recorded in the projection before the membership ends.
    fn unrecorded_membership(&self, org_id: &str) -> bool {
        self.members.contains(org_id) && !self.projected.contains(org_id)
    }

    /// Whether the owner had sessions in `org_id` (it is in the projection
    /// or the ledger) and is no longer a member of it.
    fn former(&self, org_id: &str) -> bool {
        !self.members.contains(org_id)
            && (self.projected.contains(org_id) || self.ledger.contains(org_id))
    }
}

/// The current time, Unix seconds.
fn unix_now() -> anyhow::Result<u64> {
    Ok(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs())
}

/// The real-hosted plane's [`owner_sessions`]: the owner's sessions in each
/// organization of [`HostedOwnerOrgs`] that `feeds` admits, each listed and
/// read in that organization's signed request transaction, and the
/// organizations as read, with the projection updated.
///
/// An organization the owner is a member of and the projection lacks is
/// listed even when `feeds` refuses it (opted out, or hidden by the owner):
/// when the owner has a session there it is recorded in the projection
/// (`BadgeOwnerOrgStore::record`) while the membership is live, so leaving
/// the organization later does not lose its sessions should it opt back in
/// or be shown again. Its sessions are not replayed.
async fn hosted_owner_sessions(
    service: BadgeService<'_>,
    owner: &BadgeOwner,
    feeds: &(dyn Fn(&str) -> bool + Sync),
) -> anyhow::Result<(Vec<ReplayedSession>, HostedOwnerOrgs)> {
    let user_id = owner.user_id.as_str();
    let mut orgs = HostedOwnerOrgs::read(service, user_id).await?;
    let projection = BadgeOwnerOrgStore::new(service.badge_pool);
    let mut replayed = Vec::new();
    for org_id in orgs.all() {
        let feeding = feeds(&org_id);
        let record = orgs.unrecorded_membership(&org_id);
        if !feeding && !record {
            continue;
        }
        let mut tx = service.db.begin_tenant_tx(&org_id).await?;
        let mut rows = BadgeLedgerStore::owned_session_rows_on(
            tx.as_mut(),
            user_id,
            owner.owns_unattributed_sessions,
        )
        .await?;
        // The signed context admits only `org_id`'s rows; anything else
        // would be a policy defect, and is not counted under `org_id`.
        rows.retain(|row| row.org_id == org_id);
        if record && !rows.is_empty() {
            projection.record(user_id, &org_id, unix_now()?).await?;
            orgs.projected.insert(org_id.clone());
        }
        if !feeding {
            tx.commit().await?;
            continue;
        }
        for row in rows {
            let payloads =
                BadgeLedgerStore::session_event_payloads_on(tx.as_mut(), &row.session_id).await?;
            let events = payloads
                .iter()
                .filter_map(
                    |payload| match serde_json::from_str::<SessionEvent>(payload) {
                        Ok(event) => Some(event),
                        Err(error) => {
                            tracing::warn!(%error, "skipping an undecodable durable session event");
                            None
                        }
                    },
                )
                .collect();
            let agent = crate::models::agent_choice_from_config(row.agent_config.as_deref());
            replayed.push(ReplayedSession {
                agent_family: Some(agent.agent.software.display_name()),
                run_state: run_state_of(
                    &crate::models::DatabaseSessionStore::string_to_session_status(&row.status),
                ),
                session_id: row.session_id,
                org_id: row.org_id,
                events,
            });
        }
        tx.commit().await?;
    }
    replayed.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    Ok((replayed, orgs))
}

/// The organizations `user_id` is an active member of, read on the
/// real-hosted plane through the platform's `user_memberships` resolver
/// (`ah-platform-api` `schema/rls.sql`: a `SECURITY DEFINER` function the
/// request login may execute that returns only the given user's active
/// memberships in active organizations), as the tenant middleware resolves
/// a signed-in user's organizations.
async fn member_org_ids(db: &Database, user_id: &str) -> anyhow::Result<Vec<String>> {
    use sqlx::Row;
    let rows = sqlx::query("SELECT CAST(org_id AS TEXT) AS org_id FROM user_memberships($1)")
        .bind(user_id)
        .fetch_all(db.pool())
        .await?;
    rows.iter().map(|row| Ok(row.try_get::<String, _>("org_id")?)).collect()
}

/// Replay the owner's sessions of the organizations that feed their badge
/// into the ledger, and compute the rollup at `evaluated_at` from those
/// sessions and the ledger rows counted under a feeding organization.
async fn materialize(
    service: BadgeService<'_>,
    owner: &BadgeOwner,
    config: &TelemetryBadgeConfig,
    opted_out: &[String],
    evaluated_at: u64,
) -> anyhow::Result<UserBadgeRollup> {
    let user_id = owner.user_id.as_str();
    let exclusions = org_exclusions(opted_out, config);
    let ledger = BadgeLedgerStore::new(service.badge_pool);
    // A session of an organization that opted out, or that the owner hid,
    // feeds nothing: not its tokens or runs, not the ledger.
    let replayed = owner_sessions(service, owner, &|org_id: &str| {
        exclusions.feeds(Some(org_id))
    })
    .await?;
    let observed: Vec<(&ReplayedSession, BadgeObservations)> = replayed
        .iter()
        .map(|session| {
            (
                session,
                ledger_observations(&session.session_id, &session.events),
            )
        })
        .collect();
    // The same idempotent writes the recording ingest made
    // ([`record_session_attribution`]): a session whose events reached the
    // ledger then changes nothing here. Every session's commits and requests
    // are written before any session's merges observed in Git, which only
    // mark rows that exist: a later session can observe the merge of a
    // request an earlier-sorting one never saw, and one that sorts after it
    // may be the one that opened it.
    for phase in [
        ObservationPhase::Attribution,
        ObservationPhase::MergesObserved,
    ] {
        for (session, observations) in &observed {
            let observer = BadgeObserver {
                user_id,
                org_id: &session.org_id,
            };
            record_phase(&ledger, &observer, observations, phase).await?;
        }
    }
    let inputs: Vec<BadgeSessionInput<'_>> = replayed
        .iter()
        .map(|session| BadgeSessionInput {
            session_id: &session.session_id,
            agent_family: session.agent_family,
            run_state: session.run_state,
            events: &session.events,
        })
        .collect();
    // Each row counts under the earliest observation of an organization
    // that feeds the badge now, with that observation's time and counts, and
    // not at all when no feeding organization observed it (§2 "Organization
    // of a row"): decided here, from this materialization's exclusions, so an
    // opt-out or a hide needs no further session activity to move a row
    // another organization also observed.
    let commits = ledger.counted_commits(user_id, &exclusions).await?;
    let mut requests = ledger.counted_pull_requests(user_id, &exclusions).await?;
    // With `require_forge_verified_commits` only the requests a forge webhook
    // confirmed merged count (`crate::badge_forge_webhook`).
    requests.retain(|request| config.counts_pull_request(request));
    Ok(compute_user_badge_rollup(
        &inputs,
        &commits,
        &requests,
        evaluated_at,
    ))
}

/// Which of a session's observations [`record_phase`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObservationPhase {
    /// Commits, then the requests the session opened, updated or merged.
    Attribution,
    /// The merges the session observed in Git (§ "Merges observed in Git"),
    /// which only mark request rows that already exist.
    MergesObserved,
}

/// Write one phase of `observations` to the ledger as `observer`'s.
async fn record_phase(
    ledger: &BadgeLedgerStore<'_>,
    observer: &BadgeObserver<'_>,
    observations: &BadgeObservations,
    phase: ObservationPhase,
) -> ah_local_db::Result<()> {
    if phase == ObservationPhase::Attribution {
        for commit in &observations.commits {
            ledger.record_commit(observer, commit).await?;
        }
    }
    for request in &observations.pull_requests {
        let merge_observed = request.action == BadgePullRequestAction::MergeObserved;
        if merge_observed == (phase == ObservationPhase::MergesObserved) {
            ledger.record_pull_request(observer, request).await?;
        }
    }
    Ok(())
}

/// Record `observations` in the ledger as `observer`'s: commits first, so a
/// request whose head is one of them is matched by the commit ledger as soon
/// as its row exists, then the requests, then the merges observed in Git, so
/// a merge observation finds the row of a request the same events opened.
async fn record_observations(
    ledger: &BadgeLedgerStore<'_>,
    observer: &BadgeObserver<'_>,
    observations: &BadgeObservations,
) -> ah_local_db::Result<()> {
    record_phase(
        ledger,
        observer,
        observations,
        ObservationPhase::Attribution,
    )
    .await?;
    record_phase(
        ledger,
        observer,
        observations,
        ObservationPhase::MergesObserved,
    )
    .await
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
    /// The observations were recorded in the owner's ledger, under the
    /// session's organization whether or not it feeds the badge, and the
    /// owner's materialized rollup dropped.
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
/// session of an organization that does not feed the badge, because it
/// opted out of badges or the owner hid it, is recorded as that
/// organization's observation, and the rollup leaves out what only such
/// organizations observed until one opts back in or is shown again.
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
    // A session of an organization that opted out of badges, or that the
    // owner hid, is recorded under that organization like any other: the
    // materialization leaves out what only excluded organizations observed
    // and counts it once one of them opts back in or is shown again (§2
    // "Organization of a row"). Its uploaded frames are not in the stored
    // session events the materialization replays, so skipping them here
    // would lose them for good. Which organization a row counts under is
    // not decided here, so neither the opt-outs nor the owner's settings are
    // read.
    let observer = BadgeObserver {
        user_id,
        org_id: &ownership.org_id,
    };
    record_observations(
        &BadgeLedgerStore::new(ingest.badge_pool),
        &observer,
        &observations,
    )
    .await?;
    record_hosted_owner_org(ingest, user_id, &ownership.org_id).await?;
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

/// Record `org_id` in `user_id`'s badge projection when `ingest` is the
/// real-hosted plane's and `user_id` is a member of `org_id` now
/// (§ "Badge Scope Across Organizations"): the recording ingest's half of
/// what the materialization records ([`hosted_owner_sessions`]), so an
/// organization a member leaves right after a session there stays in the
/// projection. A single-database deployment reads an owner's sessions with no
/// membership gate and records nothing.
async fn record_hosted_owner_org(
    ingest: BadgeIngest<'_>,
    user_id: &str,
    org_id: &str,
) -> anyhow::Result<()> {
    // The real-hosted plane only: a single-owner PostgreSQL database also
    // carries a tenant transaction context, but has no platform catalog and
    // so no membership resolver.
    if !(ingest.db.backend() == DatabaseBackend::Postgres
        && ingest.db.has_tenant_transaction_context()
        && !ingest.db.is_single_owner_postgres())
    {
        return Ok(());
    }
    if !member_org_ids(ingest.db, user_id).await?.iter().any(|member| member == org_id) {
        return Ok(());
    }
    BadgeOwnerOrgStore::new(ingest.badge_pool)
        .record(user_id, org_id, unix_now()?)
        .await?;
    Ok(())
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
    let service = BadgeService::local(db, sessions);
    let config = TelemetryBadgeConfigStore::new(service.badge_pool).get(&owner.user_id).await?;
    if !config.config.enabled {
        return Ok(None);
    }
    let view = badge_rollup(service, owner, now).await?;
    Ok(public_badge_rollup(&view.config.config, &view.rollup))
}

/// A badge the public endpoints may serve: the redacted rollup and what the
/// response is keyed by. Nothing in it names a repository, project,
/// organization, commit or session (§ "Privacy & Redaction Rules").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicBadge {
    /// The handle, in its stored (normalized) form.
    pub handle: String,
    /// The window the badge highlights when the URL names none.
    pub default_window: BadgeWindow,
    /// The theme the badge uses when the URL names none.
    pub default_theme: BadgeTheme,
    /// The settings revision the rollup was computed under.
    pub config_revision: i64,
    /// The 5-minute bucket the rollup was evaluated at.
    pub bucket_start: u64,
    /// The rollup, every category the owner did not opt into removed.
    pub rollup: PublicBadgeRollup,
}

/// The public badge of `handle` at `now`, for the unauthenticated endpoints
/// (§ "HTTP Endpoints & Caching Contract" §1 and §2): `None` when no user
/// holds the handle, when the handle is not a well-formed one, and when its
/// owner keeps the badge disabled — the three are not told apart (§
/// "Default-Off Gate"). The owner is resolved with [`BadgeOwner::for_user`]
/// after the handle lookup, so a single-user installation's local owner
/// also owns the sessions of tasks with no recorded creator.
pub async fn public_badge_for_handle(
    service: BadgeService<'_>,
    mode: DeploymentMode,
    handle: &str,
    now: u64,
) -> anyhow::Result<Option<PublicBadge>> {
    let Some(handle) = normalize_badge_handle(handle) else {
        return Ok(None);
    };
    let configs = TelemetryBadgeConfigStore::new(service.badge_pool);
    let Some(user_id) = configs.user_for_handle(&handle).await? else {
        return Ok(None);
    };
    // A disabled badge computes nothing.
    if !configs.get(&user_id).await?.config.enabled {
        return Ok(None);
    }
    let owner = BadgeOwner::for_user(mode, &user_id);
    let view = badge_rollup(service, &owner, now).await?;
    // The settings the rollup was read under decide: a save that disabled
    // the badge or moved the handle in between wins.
    let config = &view.config.config;
    if config.handle.as_deref() != Some(handle.as_str()) {
        return Ok(None);
    }
    let Some(rollup) = public_badge_rollup(config, &view.rollup) else {
        return Ok(None);
    };
    Ok(Some(PublicBadge {
        handle,
        default_window: config.default_window,
        default_theme: config.default_theme,
        config_revision: view.config.revision,
        bucket_start: view.bucket_start,
        rollup,
    }))
}

/// Save `user_id`'s badge settings and invalidate their materialized rollup
/// (one transaction). Returns the new settings revision. A handle another
/// user holds is refused with `ah_local_db::Error::Conflict`.
pub async fn save_telemetry_badge_config(
    db: &Database,
    user_id: &str,
    config: &TelemetryBadgeConfig,
) -> ah_local_db::Result<i64> {
    save_telemetry_badge_config_on(db.pool(), user_id, config).await
}

/// [`save_telemetry_badge_config`] on `badge_pool`
/// ([`BadgeService::badge_pool`]), the badge service's own pool on the
/// real-hosted plane: what `PUT /api/v1/user/telemetry-badge-config` calls.
pub async fn save_telemetry_badge_config_on(
    badge_pool: &sqlx::AnyPool,
    user_id: &str,
    config: &TelemetryBadgeConfig,
) -> ah_local_db::Result<i64> {
    TelemetryBadgeConfigStore::new(badge_pool).save(user_id, config).await
}

/// Set whether `org_id` opts out of badges (none of its sessions then feeds
/// any user's badge) and invalidate every materialized rollup, in one
/// transaction. Authorizing the caller as an administrator of `org_id` is
/// the endpoint's (`crate::handlers::badges`).
pub async fn save_org_badge_opt_out(
    db: &Database,
    org_id: &str,
    opted_out: bool,
) -> ah_local_db::Result<()> {
    save_org_badge_opt_out_on(db.pool(), org_id, opted_out).await
}

/// [`save_org_badge_opt_out`] on `badge_pool` ([`BadgeService::badge_pool`]):
/// what `PUT /api/v1/org/telemetry-badge-settings` calls once it has
/// authorized an administrator of `org_id`.
pub async fn save_org_badge_opt_out_on(
    badge_pool: &sqlx::AnyPool,
    org_id: &str,
    opted_out: bool,
) -> ah_local_db::Result<()> {
    BadgeOrgSettingsStore::new(badge_pool).save(org_id, opted_out).await
}

/// The organizations `owner`'s badge settings list (§ "Badge Scope Across
/// Organizations"): every organization the owner's sessions ran in or their
/// ledger counts under, and every organization they hid, each with whether it
/// opted out and whether the owner hid it. Private to the owner: organization
/// ids never reach a public output.
///
/// This is a single-database deployment's list, which knows no memberships:
/// no organization is marked as a former one.
pub async fn badge_org_inclusions(
    db: &Database,
    owner: &BadgeOwner,
) -> anyhow::Result<Vec<BadgeOrgInclusion>> {
    let config = TelemetryBadgeConfigStore::new(db.pool()).get(&owner.user_id).await?.config;
    let session_orgs = BadgeLedgerStore::new(db.pool())
        .owner_org_ids(&owner.user_id, owner.owns_unattributed_sessions)
        .await?;
    inclusions(db.pool(), &config, session_orgs, &|_| false).await
}

/// [`badge_org_inclusions`] through `service`. On the real-hosted plane the
/// list is the owner's badge projection (with every organization the owner
/// is a member of and has a session in recorded first, each read in its
/// signed request transaction) and the organizations their ledger names, on
/// the badge service pool; an organization the owner is no longer a member
/// of is marked as a former one ([`BadgeOrgInclusion::former_member`]).
pub async fn badge_org_inclusions_on(
    service: BadgeService<'_>,
    owner: &BadgeOwner,
) -> anyhow::Result<Vec<BadgeOrgInclusion>> {
    if !service.hosted() {
        return badge_org_inclusions(service.db, owner).await;
    }
    let config = TelemetryBadgeConfigStore::new(service.badge_pool)
        .get(&owner.user_id)
        .await?
        .config;
    // Replay nothing: this only records the memberships with sessions that
    // the projection lacks, so the list is the projection and the ledger.
    let (_, orgs) = hosted_owner_sessions(service, owner, &|_| false).await?;
    let mut listed = orgs.projected.clone();
    listed.extend(orgs.ledger.iter().cloned());
    inclusions(
        service.badge_pool,
        &config,
        listed.into_iter().collect(),
        &|org_id| orgs.former(org_id),
    )
    .await
}

/// The inclusion list of `orgs` (the owner's session and ledger
/// organizations) and the organizations `config` hides, each marked a
/// former membership when `former` says so.
async fn inclusions(
    badge_pool: &sqlx::AnyPool,
    config: &TelemetryBadgeConfig,
    orgs: Vec<String>,
    former: &(dyn Fn(&str) -> bool + Sync),
) -> anyhow::Result<Vec<BadgeOrgInclusion>> {
    let hidden = config.normalized_hidden_org_ids();
    let opted_out = BadgeOrgSettingsStore::new(badge_pool).opted_out_org_ids().await?;
    let mut orgs: BTreeSet<String> = orgs.into_iter().collect();
    orgs.extend(hidden.iter().cloned());
    Ok(orgs
        .into_iter()
        .map(|org_id| BadgeOrgInclusion {
            opted_out: opted_out.contains(&org_id),
            hidden: hidden.contains(&org_id),
            former_member: former(&org_id),
            org_id,
        })
        .collect())
}
