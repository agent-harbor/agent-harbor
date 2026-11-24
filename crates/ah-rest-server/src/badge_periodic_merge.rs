// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Periodic git merge detection** (`specs/Public-Telemetry-Badges.md` §1
//! item 5, "Periodic detection"; `specs/Repository-State-Fetcher.md`
//! § "Badge merge detection"; badge milestone M6).
//!
//! The finalization check (`crate::session_git`) sees a request's merge only
//! when a later session of its owner finalizes in a checkout that has
//! fetched it. This detector is a consumer of the repository state fetcher
//! in the daemon (and in a single-tenant server, the same binary), so a
//! request merged after its last session ended is observed within one
//! fetch interval:
//!
//! 1. **Candidates** are the open requests of the badge owners of the
//!    sessions this machine records, folded from their stored request
//!    events by the same fold the finalization check uses
//!    ([`crate::session_git::open_requests_of`]), each with its latest head
//!    and latest recorded base branch, younger than the badge's longest
//!    window ([`MAX_CANDIDATE_AGE`]).
//! 2. **Mapping**: a candidate's `repo_fingerprint` is matched to the remote
//!    whose canonical form fingerprints to it (computed here, never stored
//!    by the fetcher).
//! 3. **Retention and interest**: for a new candidate the detector registers
//!    interest in its remote (so it is fetched while the request is open)
//!    and keeps its head in the mirror, copied from a checkout of the remote
//!    when the mirror lacks it (a branch pushed only to a fork, or deleted on
//!    merge). Both are released when the request is observed merged or
//!    leaves the candidates (merged by a session, or aged out); each full
//!    pass also releases every interest and keep of [`CONSUMER`] no watched
//!    candidate holds, such as those of a request that left the candidates
//!    while the detector was not running. A candidate whose latest head
//!    changes has its keep moved to the new head.
//! 4. **Trigger**: a [`ah_repository_fetcher::RepositoryEvent::RemoteChanged`]
//!    of a remote with candidates, a candidate added, and the detector's own
//!    reconciliation (at start, every [`DetectorSettings::candidate_refresh`]
//!    and when its receiver lagged). A candidate is judged again only when
//!    its deciding commit moved, its latest head or base changed, or its
//!    last judgment could not be made (its head was in neither the mirror
//!    nor the checkout, or a check failed): the detector keeps the last
//!    deciding commit it judged against (notifications are not durable;
//!    § "Reading and subscribing").
//! 5. **Judge** by the shared rule: the deciding commit read from the
//!    fetcher's model of the remote
//!    ([`ah_badge_attribution::RemoteModelTips`], the one
//!    [`ah_badge_attribution::deciding_commit`]), then the three checks
//!    ([`ah_badge_attribution::merge_evidence_in`]) in the fetcher's mirror
//!    ([`MirrorGit`]), with a checkout of the remote as a transient
//!    alternate. Blinded patch ids are cached per remote and commit.
//! 6. **Record**: a session-less observation
//!    ([`BadgeMergeObservation`], the round's confirmation time as its
//!    timestamp) is applied to this machine's ledger through the update-only
//!    rule for the candidate's owner
//!    (`ah_local_db::BadgeLedgerStore::record_session_less_merges`), and
//!    queued for `POST /api/v1/user/badge-observations` to each target of an
//!    installed [`BadgeObservationDelivery`] that holds one of the request's
//!    own sessions (D6: the `--remote-server` uploader's server, each
//!    catalog server the daemon streams sessions to; never a server that
//!    holds none of them). Each target has its own bounded queue, retried
//!    each pass, the targets delivered concurrently.
//!
//! The cadence of the full pass and the lookback are
//! [`DetectorSettings`] (`[badges] merge-detector-interval` and
//! `merge-detector-lookback`, D7).
//!
//! **Privacy.** Nothing leaves the detector but the blinded fields of
//! [`BadgeMergeObservation`]; the base branch, remote names, URLs and patch
//! ids stay in it. Logs carry counts and the fetcher's remote ids (which
//! are local hashes), never a fingerprint or a head.
//!
//! **Restart.** The detector keeps no durable state of its own: a request it
//! observed merged is still open in the session events fold (the
//! observation belongs to no session), so after a restart it is judged once
//! more, observed again and delivered again. The ledger rule is idempotent,
//! so this is also how an undelivered observation survives a restart.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use ah_badge_attribution::{
    GitError, MergeCandidate, MergeGit, PatchIdCache, RemoteModelTips, RepoIdentity,
    deciding_commit, is_object_id, merge_evidence_in, patch_id_digest, session_less_observation,
};
use ah_domain_types::telemetry_badge::BadgeSessionLessMerge;
use ah_local_db::{BadgeLedgerStore, Database, RemoteRecord, RepositoryFetcherStore};
use ah_repository_fetcher::{
    FetcherService, GitFailure, GitFailureKind, MirrorReader, RepositoryEvent,
};
use ah_rest_api_contract::telemetry_badge::{
    BadgeMergeObservation, BadgeObservationsRequest, MAX_BADGE_OBSERVATIONS,
    MAX_BADGE_OBSERVATIONS_BODY_BYTES,
};
use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info, warn};

use crate::DeploymentMode;
use crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID;
use crate::models::SessionStore;
use crate::telemetry_badges::BadgeOwner;

/// The fetcher consumer name the detector's interests and keeps are
/// registered under.
pub const CONSUMER: &str = "badges";

/// The oldest request the detector watches: the badge's longest window
/// (90 days). An older request counts in no window, so its merge changes
/// no badge.
pub const MAX_CANDIDATE_AGE: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// The most observations waiting for delivery to one target (each server has
/// its own queue); past it the oldest are dropped (logged). A restart
/// re-derives them (module documentation).
const MAX_PENDING_DELIVERIES: usize = 4096;

/// The longest one delivery attempt may take; past it the attempt counts as
/// failed and the observations wait for the next pass, so a server that
/// accepts the connection and never answers cannot stall the detector (the
/// REST client bounds only the connect).
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// The most commits one remote's patch id cache holds before it is cleared:
/// a bound on the daemon's memory for a remote with a very long history.
const MAX_CACHED_PATCH_IDS: usize = 200_000;

/// The most commits one `git log -p` of [`MirrorGit::patch_ids`] names, so a
/// command line stays short on every platform.
const PATCH_ID_BATCH: usize = 256;

/// The request's own sessions: the ids of the owner's sessions whose
/// recorded events opened or updated the request or named its base branch
/// (the sessions the fold read it from).
pub type RequestSessions = BTreeSet<String>;

/// Where a daemon sends its session-less observations: the servers that hold
/// one of the request's own sessions, each under the access those sessions
/// are streamed with (`specs/Public-Telemetry-Badges.md` §2 item 2,
/// "Session-less merge observations", as amended for D6).
///
/// One delivery may stand for several servers (the daemon's catalog pool is
/// one): each is a **target**, named by a string stable for as long as the
/// server is configured, and has its own queue in the detector.
#[async_trait]
pub trait BadgeObservationDelivery: Send + Sync {
    /// The targets that hold one of `sessions` for `owner`, and so receive
    /// that request's observation. Never a target that holds none of them:
    /// a server must not learn of a request another server holds. Called
    /// once per observed merge, off the async executor's hot path; may read
    /// small files.
    fn targets_for(&self, owner: &BadgeOwner, sessions: &RequestSessions) -> Vec<String>;

    /// Whether `target` is still one this delivery can reach (still
    /// configured). The detector drops the queue of a target that is not.
    fn still_configured(&self, _target: &str) -> bool {
        true
    }

    /// Deliver one request of at most [`MAX_BADGE_OBSERVATIONS`] to
    /// `target`; an error leaves the observations queued for a later
    /// attempt.
    async fn deliver(&self, target: &str, request: &BadgeObservationsRequest)
    -> anyhow::Result<()>;
}

/// Which of the daemon's sessions one server holds: the record the daemon's
/// upload path keeps of what that server acknowledged.
pub trait StreamedSessions: Send + Sync {
    /// Whether the server holds `session_id` (it acknowledged at least one
    /// of its records and did not give it up).
    fn holds(&self, session_id: &str) -> bool;
}

impl<F> StreamedSessions for F
where
    F: Fn(&str) -> bool + Send + Sync,
{
    fn holds(&self, session_id: &str) -> bool {
        self(session_id)
    }
}

/// A delivery over one REST client to one server: the server the daemon's
/// M10 uploader streams its sessions' recordings to (`--remote-server`,
/// signed in with `ah login`), under the same credential. An observation is
/// delivered only when that server holds one of the request's sessions
/// ([`StreamedSessions`]); the server applies it to the caller's own rows
/// only.
pub struct RestObservationDelivery {
    target: String,
    client: ah_rest_client::RestClient,
    streamed: Arc<dyn StreamedSessions>,
}

impl RestObservationDelivery {
    /// A delivery to `target` through `client`, which carries the user's
    /// credential, for the requests whose sessions `streamed` says the
    /// server holds.
    pub fn new(
        target: impl Into<String>,
        client: ah_rest_client::RestClient,
        streamed: Arc<dyn StreamedSessions>,
    ) -> Self {
        Self {
            target: target.into(),
            client,
            streamed,
        }
    }
}

#[async_trait]
impl BadgeObservationDelivery for RestObservationDelivery {
    fn targets_for(&self, _owner: &BadgeOwner, sessions: &RequestSessions) -> Vec<String> {
        if sessions.iter().any(|session| self.streamed.holds(session)) {
            vec![self.target.clone()]
        } else {
            Vec::new()
        }
    }

    async fn deliver(
        &self,
        target: &str,
        request: &BadgeObservationsRequest,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(target == self.target, "not this delivery's target");
        Ok(self.client.post_badge_observations(request).await?)
    }
}

/// Where the daemon installs its [`BadgeObservationDelivery`]s, by name
/// (`remote-server`, `servers`); empty by default (a server, or a daemon
/// with no upload server), in which case the observations are applied to
/// this machine's ledger only. Cloning shares it.
#[derive(Clone, Default)]
pub struct BadgeObservationDeliverySlot {
    inner: Arc<RwLock<BTreeMap<String, Arc<dyn BadgeObservationDelivery>>>>,
}

impl std::fmt::Debug for BadgeObservationDeliverySlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BadgeObservationDeliverySlot")
            .field(
                "installed",
                &self.all().into_iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl BadgeObservationDeliverySlot {
    /// Install `delivery` under `name`, replacing one installed under it.
    pub fn install(&self, name: &str, delivery: Arc<dyn BadgeObservationDelivery>) {
        self.inner
            .write()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(name.to_string(), delivery);
    }

    /// The installed deliveries, by name.
    pub fn all(&self) -> Vec<(String, Arc<dyn BadgeObservationDelivery>)> {
        self.inner
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .map(|(name, delivery)| (name.clone(), Arc::clone(delivery)))
            .collect()
    }

    /// Whether any delivery is installed.
    pub fn is_empty(&self) -> bool {
        self.inner.read().unwrap_or_else(|poison| poison.into_inner()).is_empty()
    }
}

/// One delivery queue's key: the installed delivery's name and its target.
type QueueKey = (String, String);

/// The detector's cadences: `[badges] merge-detector-interval` and
/// `merge-detector-lookback` (`specs/Configuration.md` § "`[badges]`
/// Section"), over these defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectorSettings {
    /// How often the candidates are folded again (a request a session just
    /// opened becomes a candidate), a full pass runs and an undelivered
    /// observation is retried (`merge-detector-interval`, default 1m).
    pub candidate_refresh: Duration,
    /// The oldest request watched (`merge-detector-lookback`, default and at
    /// most [`MAX_CANDIDATE_AGE`]).
    pub max_age: Duration,
}

impl DetectorSettings {
    /// These settings with the validated `[badges]` section laid over them:
    /// a key it sets replaces the setting, the rest stand. The lookback is
    /// capped at [`MAX_CANDIDATE_AGE`] (validation already refuses more).
    pub fn with_badges_settings(self, settings: &ah_config_types::badges::BadgesSettings) -> Self {
        Self {
            candidate_refresh: settings.merge_detector_interval.unwrap_or(self.candidate_refresh),
            max_age: settings
                .merge_detector_lookback
                .unwrap_or(self.max_age)
                .min(MAX_CANDIDATE_AGE),
        }
    }
}

impl Default for DetectorSettings {
    fn default() -> Self {
        Self {
            candidate_refresh: Duration::from_secs(60),
            max_age: MAX_CANDIDATE_AGE,
        }
    }
}

/// One merge the detector observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedMerge {
    /// The badge owner whose request it is.
    pub owner: String,
    /// The fetcher organization and remote it was judged in.
    pub org_id: String,
    /// The remote (the fetcher's id).
    pub remote_id: String,
    /// The session-less observation.
    pub observation: BadgeMergeObservation,
    /// Whether the owner's ledger row changed.
    pub ledger_changed: bool,
}

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassReport {
    /// Open requests folded (all owners), before mapping.
    pub candidates: usize,
    /// Candidates watched after the pass (mapped to a remote, not yet seen
    /// merged).
    pub watched: usize,
    /// Candidates judged against a moved deciding commit.
    pub judged: usize,
    /// The merges observed.
    pub merges: Vec<DetectedMerge>,
    /// Observations delivered to the remote ledgers by this pass (all
    /// targets).
    pub delivered: usize,
    /// Observations still waiting for delivery (all targets).
    pub pending_delivery: usize,
    /// Observations delivered by this pass, by target.
    pub delivered_to: BTreeMap<String, usize>,
    /// Observations still waiting, by target.
    pub pending_by_target: BTreeMap<String, usize>,
}

/// A candidate's identity: its owner, repository, forge and number.
type CandidateKey = (String, String, &'static str, u64);

fn key_of(owner: &BadgeOwner, candidate: &MergeCandidate) -> CandidateKey {
    (
        owner.user_id.clone(),
        candidate.repo_fingerprint.clone(),
        candidate.forge_kind.as_str(),
        candidate.number,
    )
}

/// The key the candidate's interest and keep are registered under in the
/// fetcher: a digest of its identity, so the fetcher's tables hold no
/// fingerprint or user id in the clear.
fn fetcher_key(key: &CandidateKey) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ah-badge-periodic-v1:");
    for part in [key.0.as_str(), key.1.as_str(), key.2] {
        hasher.update(part.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(key.3.to_string().as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

/// A watched candidate.
#[derive(Debug, Clone)]
struct Watched {
    owner: BadgeOwner,
    candidate: MergeCandidate,
    /// The request's own sessions (where its observation may be delivered).
    sessions: RequestSessions,
    org_id: String,
    remote_id: String,
    /// The deciding commit it was last judged against, and the remote's
    /// generation then; `None` until judged.
    judged: Option<(Option<String>, i64)>,
}

/// The detector's memory (module documentation, "Restart").
#[derive(Default)]
struct DetectorState {
    watched: BTreeMap<CandidateKey, Watched>,
    /// Observed merged in this process: never watched again.
    settled: BTreeSet<CandidateKey>,
    /// Blinded patch ids per `(org, remote)`.
    patch_ids: HashMap<(String, String), PatchIdCache>,
    /// Observations waiting for delivery, one queue per target.
    pending: BTreeMap<QueueKey, Vec<BadgeMergeObservation>>,
}

/// The next delivery request of the non-empty `pending` queue: its first
/// observations, at most [`MAX_BADGE_OBSERVATIONS`] and no more than fit the
/// route's body limit ([`MAX_BADGE_OBSERVATIONS_BODY_BYTES`]), the count
/// halved until they do, and never fewer than one. 256 observations of
/// SHA-256 heads with long numbers do not fit, and a body the server
/// refuses would block the queue for good.
fn next_delivery(pending: &[BadgeMergeObservation]) -> BadgeObservationsRequest {
    let mut count = pending.len().min(MAX_BADGE_OBSERVATIONS);
    loop {
        let request = BadgeObservationsRequest {
            observations: pending[..count].to_vec(),
        };
        let fits = serde_json::to_vec(&request)
            .is_ok_and(|body| body.len() <= MAX_BADGE_OBSERVATIONS_BODY_BYTES);
        if fits || count <= 1 {
            return request;
        }
        count /= 2;
    }
}

/// Deliver `queue` to `target` in requests of at most
/// [`MAX_BADGE_OBSERVATIONS`] ([`next_delivery`]), each attempt bounded by
/// [`DELIVERY_TIMEOUT`], stopping at the first failure. Answers how many were
/// delivered and what is left.
async fn deliver_queue(
    delivery: &dyn BadgeObservationDelivery,
    target: &str,
    mut queue: Vec<BadgeMergeObservation>,
) -> (usize, Vec<BadgeMergeObservation>) {
    let mut delivered = 0;
    while !queue.is_empty() {
        let request = next_delivery(&queue);
        let count = request.observations.len();
        match tokio::time::timeout(DELIVERY_TIMEOUT, delivery.deliver(target, &request)).await {
            Ok(Ok(())) => {
                queue.drain(..count);
                delivered += count;
            }
            Ok(Err(error)) => {
                warn!(
                    target = %target,
                    pending = queue.len(),
                    "badge merge detector: delivery refused; retried later: {error:#}"
                );
                break;
            }
            Err(_) => {
                warn!(
                    target = %target,
                    pending = queue.len(),
                    "badge merge detector: delivery timed out; retried later"
                );
                break;
            }
        }
    }
    (delivered, queue)
}

/// The periodic merge detector (module documentation).
pub struct PeriodicMergeDetector {
    db: Arc<Database>,
    ledger_pool: sqlx::AnyPool,
    sessions: Arc<dyn SessionStore>,
    service: Arc<FetcherService>,
    mode: DeploymentMode,
    delivery: BadgeObservationDeliverySlot,
    settings: DetectorSettings,
    state: tokio::sync::Mutex<DetectorState>,
}

impl std::fmt::Debug for PeriodicMergeDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeriodicMergeDetector")
            .field("mode", &self.mode)
            .field("delivery", &self.delivery)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// Seconds since the Unix epoch.
fn unix_now() -> u64 {
    ah_badge_attribution::unix_now()
}

/// A model timestamp (`confirmed_at`) in Unix seconds.
fn unix_seconds(timestamp: &str) -> Option<u64> {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
        return u64::try_from(parsed.timestamp()).ok();
    }
    chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .and_then(|naive| u64::try_from(naive.and_utc().timestamp()).ok())
}

impl PeriodicMergeDetector {
    /// A detector over `db` (the sessions, tasks and the fetcher's model),
    /// writing the ledger on `ledger_pool`, reading the owners' request
    /// events through `sessions`, consuming `service`, delivering through
    /// `delivery` when one is installed.
    pub fn new(
        db: Arc<Database>,
        ledger_pool: sqlx::AnyPool,
        sessions: Arc<dyn SessionStore>,
        service: Arc<FetcherService>,
        mode: DeploymentMode,
        delivery: BadgeObservationDeliverySlot,
        settings: DetectorSettings,
    ) -> Self {
        Self {
            db,
            ledger_pool,
            sessions,
            service,
            mode,
            delivery,
            settings,
            state: tokio::sync::Mutex::new(DetectorState::default()),
        }
    }

    /// The badge owners of the sessions this machine records (§2 item 2,
    /// "Who the user is").
    async fn owners(&self) -> anyhow::Result<Vec<BadgeOwner>> {
        let (users, unattributed) =
            BadgeLedgerStore::new(self.db.pool()).session_owner_ids().await?;
        let mut owners: Vec<BadgeOwner> =
            users.iter().map(|user| BadgeOwner::for_user(self.mode, user)).collect();
        if unattributed
            && matches!(self.mode, DeploymentMode::SingleUser)
            && !users.iter().any(|user| user == SINGLE_USER_PRINCIPAL_ID)
        {
            owners.push(BadgeOwner::for_user(self.mode, SINGLE_USER_PRINCIPAL_ID));
        }
        Ok(owners)
    }

    /// The open requests of every owner, younger than the maximum age, by
    /// key (step 1).
    async fn candidates(
        &self,
        now: u64,
    ) -> anyhow::Result<BTreeMap<CandidateKey, (BadgeOwner, MergeCandidate, u64, RequestSessions)>>
    {
        let mut candidates = BTreeMap::new();
        let max_age = self.settings.max_age.as_secs();
        for owner in self.owners().await? {
            let sessions = match self.sessions.badge_request_events_of_owner(&owner).await {
                Ok(sessions) => sessions,
                Err(error) => {
                    warn!("badge merge detector: cannot read an owner's requests: {error:#}");
                    continue;
                }
            };
            for (candidate, opened_at, own) in
                crate::session_git::open_requests_with_sessions_of(&sessions)
            {
                if !is_object_id(&candidate.head_sha) || now.saturating_sub(opened_at) > max_age {
                    continue;
                }
                candidates.insert(
                    key_of(&owner, &candidate),
                    (owner.clone(), candidate, opened_at, own),
                );
            }
        }
        Ok(candidates)
    }

    /// Every remote of the fetcher's model with a canonical form, by the
    /// fingerprint of that form (step 2): the first organization's when
    /// several hold it.
    async fn remotes_by_fingerprint(&self) -> anyhow::Result<HashMap<String, RemoteRecord>> {
        let store = RepositoryFetcherStore::new(self.db.pool());
        let mut remotes = HashMap::new();
        for org in store.org_ids().await? {
            for record in store.remotes(&org).await? {
                let Some(canonical) = record.canonical_remote.clone() else {
                    continue;
                };
                let fingerprint = RepoIdentity::Remote(canonical).repo_fingerprint();
                remotes.entry(fingerprint).or_insert(record);
            }
        }
        Ok(remotes)
    }

    /// The checkouts the fetcher maps to a remote that still exist.
    async fn checkouts_of(&self, org_id: &str, remote_id: &str) -> Vec<PathBuf> {
        match RepositoryFetcherStore::new(self.db.pool())
            .checkouts_of_remote(org_id, remote_id)
            .await
        {
            Ok(checkouts) => {
                let mut paths: Vec<PathBuf> = checkouts
                    .into_iter()
                    .map(|checkout| PathBuf::from(checkout.checkout_path))
                    .filter(|path| path.exists())
                    .collect();
                paths.dedup();
                paths
            }
            Err(error) => {
                warn!(
                    remote = remote_id,
                    "badge merge detector: cannot read checkouts: {error:#}"
                );
                Vec::new()
            }
        }
    }

    /// Register interest in a new candidate's remote and keep its head
    /// (step 3), copying it from a checkout when the mirror lacks it.
    async fn retain(&self, key: &CandidateKey, watched: &Watched, opened_age: Duration) {
        let fetcher_key = fetcher_key(key);
        let ttl = self
            .settings
            .max_age
            .saturating_sub(opened_age)
            .max(Duration::from_secs(60 * 60));
        if let Err(error) = self
            .service
            .register_interest(
                &watched.org_id,
                &watched.remote_id,
                CONSUMER,
                &fetcher_key,
                ttl,
            )
            .await
        {
            warn!(
                remote = %watched.remote_id,
                "badge merge detector: cannot register interest: {error:#}"
            );
        }
        let fetcher = self.service.fetcher();
        let head = watched.candidate.head_sha.as_str();
        if fetcher
            .keep(
                &watched.org_id,
                &watched.remote_id,
                CONSUMER,
                head,
                &fetcher_key,
                None,
            )
            .await
            .is_ok()
        {
            return;
        }
        for checkout in self.checkouts_of(&watched.org_id, &watched.remote_id).await {
            match fetcher
                .keep(
                    &watched.org_id,
                    &watched.remote_id,
                    CONSUMER,
                    head,
                    &fetcher_key,
                    Some(&checkout),
                )
                .await
            {
                Ok(outcome) => {
                    debug!(remote = %watched.remote_id, ?outcome, "badge merge detector: head kept");
                    return;
                }
                Err(error) => debug!(
                    remote = %watched.remote_id,
                    "badge merge detector: a checkout cannot give the head: {error:#}"
                ),
            }
        }
        // Not fatal: the head may reach the mirror with a later round, and
        // the judge reads the checkouts as a transient alternate.
        debug!(remote = %watched.remote_id, "badge merge detector: the head is not kept yet");
    }

    /// Release a candidate's interest and keep.
    async fn release(&self, key: &CandidateKey, watched: &Watched) {
        let fetcher_key = fetcher_key(key);
        if let Err(error) = self
            .service
            .release_interest(&watched.org_id, &watched.remote_id, CONSUMER, &fetcher_key)
            .await
        {
            warn!(remote = %watched.remote_id, "badge merge detector: cannot release interest: {error:#}");
        }
        if let Err(error) = self
            .service
            .fetcher()
            .release(&watched.org_id, &watched.remote_id, CONSUMER, &fetcher_key)
            .await
        {
            warn!(remote = %watched.remote_id, "badge merge detector: cannot release a kept head: {error:#}");
        }
    }

    /// One full pass: fold the candidates, map and retain the new ones,
    /// release those that left, judge every candidate whose deciding commit
    /// moved, record and deliver (module documentation). What a test calls
    /// after a fetcher round.
    pub async fn pass(&self) -> anyhow::Result<PassReport> {
        let now = unix_now();
        let current = self.candidates(now).await?;
        let remotes = self.remotes_by_fingerprint().await?;
        let mut state = self.state.lock().await;
        let mut report = PassReport {
            candidates: current.len(),
            ..PassReport::default()
        };

        // Candidates that left the fold (merged by a session, aged out, a
        // session deleted) are released.
        let gone: Vec<CandidateKey> = state
            .watched
            .keys()
            .filter(|key| !current.contains_key(*key))
            .cloned()
            .collect();
        for key in gone {
            if let Some(watched) = state.watched.remove(&key) {
                self.release(&key, &watched).await;
            }
        }
        state.settled.retain(|key| current.contains_key(key));

        // New candidates are mapped and retained; a watched one whose
        // latest head or base changed (a later session pushed to the
        // request, or retargeted it) is judged anew as it now is, its keep
        // moved to the new head.
        for (key, (owner, candidate, opened_at, sessions)) in current {
            if state.settled.contains(&key) {
                continue;
            }
            let age = Duration::from_secs(now.saturating_sub(opened_at));
            if let Some(previous) = state.watched.get(&key).cloned() {
                if previous.candidate == candidate {
                    // A later session may have joined the request without
                    // changing it: it is one of its sessions from now on.
                    if previous.sessions != sessions {
                        if let Some(watched) = state.watched.get_mut(&key) {
                            watched.sessions = sessions;
                        }
                    }
                    continue;
                }
                let head_moved = previous.candidate.head_sha != candidate.head_sha;
                let updated = Watched {
                    candidate,
                    sessions,
                    judged: None,
                    ..previous.clone()
                };
                if head_moved {
                    self.release(&key, &previous).await;
                    self.retain(&key, &updated, age).await;
                }
                state.watched.insert(key, updated);
                continue;
            }
            let Some(record) = remotes.get(&candidate.repo_fingerprint) else {
                // No checkout of this machine names the request's
                // repository (yet): nothing to fetch it from.
                continue;
            };
            let watched = Watched {
                owner,
                candidate,
                sessions,
                org_id: record.org_id.clone(),
                remote_id: record.remote_id.clone(),
                judged: None,
            };
            self.retain(&key, &watched, age).await;
            state.watched.insert(key, watched);
        }

        self.judge_and_record(&mut state, &remotes, &mut report).await;
        self.release_orphans(&state).await;
        self.deliver_pending(&mut state, &mut report).await;
        report.watched = state.watched.len();
        Ok(report)
    }

    /// Release every interest and keep registered under [`CONSUMER`] that
    /// no watched candidate holds. The detector's memory is its process
    /// alone, so this is how the interests and keeps of candidates that left
    /// the fold while it was not running (a request a session merged, or
    /// that aged out, before a restart) are released, as are those whose
    /// release failed earlier. Runs at the end of each full pass, when every
    /// candidate still open is watched again.
    async fn release_orphans(&self, state: &DetectorState) {
        let held: HashSet<(&str, &str, String)> = state
            .watched
            .iter()
            .map(|(key, watched)| {
                (
                    watched.org_id.as_str(),
                    watched.remote_id.as_str(),
                    fetcher_key(key),
                )
            })
            .collect();
        let orphaned =
            |org: &str, remote: &str, key: &str| !held.contains(&(org, remote, key.to_string()));
        let store = RepositoryFetcherStore::new(self.db.pool());
        match store.live_interests().await {
            Ok(interests) => {
                for interest in interests.into_iter().filter(|interest| {
                    interest.consumer == CONSUMER
                        && orphaned(
                            &interest.org_id,
                            &interest.remote_id,
                            &interest.interest_key,
                        )
                }) {
                    if let Err(error) = self
                        .service
                        .release_interest(
                            &interest.org_id,
                            &interest.remote_id,
                            CONSUMER,
                            &interest.interest_key,
                        )
                        .await
                    {
                        warn!(remote = %interest.remote_id, "badge merge detector: cannot release interest: {error:#}");
                    }
                }
            }
            Err(error) => warn!("badge merge detector: cannot read interests: {error:#}"),
        }
        let orgs = match store.org_ids().await {
            Ok(orgs) => orgs,
            Err(error) => {
                warn!("badge merge detector: cannot read organizations: {error:#}");
                return;
            }
        };
        for org in orgs {
            let records = match store.remotes(&org).await {
                Ok(records) => records,
                Err(error) => {
                    warn!("badge merge detector: cannot read remotes: {error:#}");
                    continue;
                }
            };
            for record in records {
                let keys: BTreeSet<String> = match store.keeps(&org, &record.remote_id).await {
                    Ok(keeps) => keeps
                        .into_iter()
                        .filter(|keep| {
                            keep.consumer == CONSUMER
                                && orphaned(&org, &record.remote_id, &keep.keep_key)
                        })
                        .map(|keep| keep.keep_key)
                        .collect(),
                    Err(error) => {
                        warn!(remote = %record.remote_id, "badge merge detector: cannot read keeps: {error:#}");
                        continue;
                    }
                };
                for key in keys {
                    if let Err(error) = self
                        .service
                        .fetcher()
                        .release(&org, &record.remote_id, CONSUMER, &key)
                        .await
                    {
                        warn!(remote = %record.remote_id, "badge merge detector: cannot release a kept head: {error:#}");
                    }
                }
            }
        }
    }

    /// Judge the watched candidates of the remotes whose model changed,
    /// without folding the candidates again: what a `RemoteChanged` runs.
    pub async fn judge_changed(&self) -> anyhow::Result<PassReport> {
        let remotes = self.remotes_by_fingerprint().await?;
        let mut state = self.state.lock().await;
        let mut report = PassReport::default();
        self.judge_and_record(&mut state, &remotes, &mut report).await;
        self.deliver_pending(&mut state, &mut report).await;
        report.watched = state.watched.len();
        Ok(report)
    }

    /// Whether a candidate is watched on `(org_id, remote_id)`.
    async fn watches(&self, org_id: &str, remote_id: &str) -> bool {
        self.state
            .lock()
            .await
            .watched
            .values()
            .any(|watched| watched.org_id == org_id && watched.remote_id == remote_id)
    }

    /// Steps 5 and 6 for every remote with a watched candidate.
    async fn judge_and_record(
        &self,
        state: &mut DetectorState,
        remotes: &HashMap<String, RemoteRecord>,
        report: &mut PassReport,
    ) {
        let records: HashMap<(String, String), &RemoteRecord> = remotes
            .values()
            .map(|record| ((record.org_id.clone(), record.remote_id.clone()), record))
            .collect();
        let groups: BTreeSet<(String, String)> = state
            .watched
            .values()
            .map(|watched| (watched.org_id.clone(), watched.remote_id.clone()))
            .collect();
        for group in groups {
            let Some(record) = records.get(&group) else {
                continue;
            };
            // The model is what the last successful round confirmed; a
            // remote no round has confirmed decides nothing yet.
            let Some(confirmed_at) = record.confirmed_at.as_deref().and_then(unix_seconds) else {
                continue;
            };
            let Some(canonical) = record.canonical_remote.clone() else {
                continue;
            };
            let branches = match self.service.fetcher().branches(&group.0, &group.1).await {
                Ok(branches) => branches,
                Err(error) => {
                    warn!(remote = %group.1, "badge merge detector: cannot read branches: {error:#}");
                    continue;
                }
            };
            let tips = RemoteModelTips {
                repo_fingerprint: RepoIdentity::Remote(canonical).repo_fingerprint(),
                branches,
                default_tip: record.default_tip.clone(),
            };
            // Which candidates' deciding commit moved since they were judged.
            let mut due: Vec<(CandidateKey, MergeCandidate, Option<String>)> = Vec::new();
            for (key, watched) in &mut state.watched {
                if (watched.org_id.as_str(), watched.remote_id.as_str())
                    != (group.0.as_str(), group.1.as_str())
                {
                    continue;
                }
                let decided = deciding_commit(
                    &tips,
                    &watched.candidate.repo_fingerprint,
                    watched.candidate.base_branch.as_deref(),
                )
                .ok()
                .flatten();
                match &watched.judged {
                    Some((judged, _)) if *judged == decided => {
                        watched.judged = Some((decided, record.generation));
                    }
                    _ => due.push((key.clone(), watched.candidate.clone(), decided)),
                }
            }
            if due.is_empty() {
                continue;
            }
            let reader = match self.service.fetcher().mirror_reader(&group.0, &group.1) {
                Ok(reader) => reader,
                Err(error) => {
                    debug!(remote = %group.1, "badge merge detector: no mirror yet: {error:#}");
                    continue;
                }
            };
            let checkouts = self.checkouts_of(&group.0, &group.1).await;
            let mut cache = state.patch_ids.remove(&group).unwrap_or_default();
            if cache.len() > MAX_CACHED_PATCH_IDS {
                cache.clear();
            }
            let judged = tokio::task::spawn_blocking(move || {
                let git = MirrorGit::new(reader, &checkouts);
                let mut results = Vec::with_capacity(due.len());
                for (key, candidate, decided) in due {
                    let outcome = match &decided {
                        None => Ok(None),
                        // A head neither the mirror nor the checkout holds
                        // (not kept yet, no checkout mapped yet) cannot be
                        // judged: an error, so the candidate is judged
                        // again at the next pass rather than remembered as
                        // not merged until its deciding branch moves.
                        Some(_) if !git.has_commit(&candidate.head_sha).unwrap_or(false) => {
                            Err(GitError::Parse {
                                command: "cat-file".into(),
                                detail: "the head is not in the mirror".into(),
                            })
                        }
                        Some(decided) => {
                            merge_evidence_in(&git, &candidate.head_sha, decided, &mut cache)
                        }
                    };
                    results.push((key, candidate, decided, outcome));
                }
                (results, cache)
            })
            .await;
            let (results, cache) = match judged {
                Ok(judged) => judged,
                Err(error) => {
                    warn!(remote = %group.1, "badge merge detector: the judge failed: {error}");
                    continue;
                }
            };
            state.patch_ids.insert(group.clone(), cache);
            for (key, candidate, decided, outcome) in results {
                report.judged += 1;
                let evidence = match outcome {
                    Ok(evidence) => evidence,
                    Err(error) => {
                        // Judged again at the next pass: `judged` stays as it
                        // was.
                        debug!(remote = %group.1, "badge merge detector: a check failed: {error}");
                        continue;
                    }
                };
                let Some(evidence) = evidence else {
                    if let Some(watched) = state.watched.get_mut(&key) {
                        watched.judged = Some((decided, record.generation));
                    }
                    continue;
                };
                let Some(watched) = state.watched.remove(&key) else {
                    continue;
                };
                let observation = session_less_observation(&candidate, evidence, confirmed_at);
                let ledger_changed = self.record(&watched.owner, &observation).await;
                self.queue_for_delivery(state, &watched, &observation).await;
                self.release(&key, &watched).await;
                state.settled.insert(key);
                report.merges.push(DetectedMerge {
                    owner: watched.owner.user_id.clone(),
                    org_id: watched.org_id.clone(),
                    remote_id: watched.remote_id.clone(),
                    observation,
                    ledger_changed,
                });
            }
        }
        if !report.merges.is_empty() {
            info!(
                merges = report.merges.len(),
                "badge merge detector: merges observed in the fetcher's mirrors"
            );
        }
    }

    /// Apply one observation to this machine's ledger for `owner` (step 6);
    /// answers whether the owner's row changed.
    async fn record(&self, owner: &BadgeOwner, observation: &BadgeMergeObservation) -> bool {
        let merge = BadgeSessionLessMerge {
            repo_fingerprint: observation.repo_fingerprint.clone(),
            forge_kind: observation.forge_kind.as_str().to_string(),
            pr_number: observation.pr_number,
            head_sha: observation.head_sha.clone(),
            observed_at: observation.timestamp,
        };
        match BadgeLedgerStore::new(&self.ledger_pool)
            .record_session_less_merges(&owner.user_id, &[merge])
            .await
        {
            Ok(changed) => changed > 0,
            Err(error) => {
                warn!("badge merge detector: cannot record an observation: {error:#}");
                false
            }
        }
    }

    /// Queue `observation` for every target of an installed delivery that
    /// holds one of the request's own sessions (D6: never a server that
    /// holds none of them). Each target's queue is bounded on its own.
    async fn queue_for_delivery(
        &self,
        state: &mut DetectorState,
        watched: &Watched,
        observation: &BadgeMergeObservation,
    ) {
        for (name, delivery) in self.delivery.all() {
            let owner = watched.owner.clone();
            let sessions = watched.sessions.clone();
            // The routing reads the upload records the daemon keeps beside
            // each recording: small files, read off the executor.
            let targets =
                match tokio::task::spawn_blocking(move || delivery.targets_for(&owner, &sessions))
                    .await
                {
                    Ok(targets) => targets,
                    Err(error) => {
                        warn!(delivery = %name, "badge merge detector: routing failed: {error}");
                        continue;
                    }
                };
            for target in targets {
                let queue = state.pending.entry((name.clone(), target.clone())).or_default();
                queue.push(observation.clone());
                if queue.len() > MAX_PENDING_DELIVERIES {
                    let excess = queue.len() - MAX_PENDING_DELIVERIES;
                    queue.drain(..excess);
                    warn!(
                        target = %target,
                        dropped = excess,
                        "badge merge detector: too many undelivered observations for this \
                         server; the oldest wait for a restart"
                    );
                }
            }
        }
    }

    /// Deliver every target's queued observations, the targets concurrently
    /// so that a failing or silent server delays no other; within one
    /// target in requests of at most [`MAX_BADGE_OBSERVATIONS`], stopping at
    /// its first failure (retried at the next pass). The queue of a target
    /// its delivery no longer reaches (removed from the catalog), or whose
    /// delivery is gone, is dropped.
    async fn deliver_pending(&self, state: &mut DetectorState, report: &mut PassReport) {
        let installed: BTreeMap<String, Arc<dyn BadgeObservationDelivery>> =
            self.delivery.all().into_iter().collect();
        let queues = std::mem::take(&mut state.pending);
        let mut attempts = Vec::new();
        for ((name, target), queue) in queues {
            let Some(delivery) = installed.get(&name).cloned() else {
                warn!(delivery = %name, dropped = queue.len(), "badge merge detector: the delivery is gone; its observations are dropped");
                continue;
            };
            if !delivery.still_configured(&target) {
                info!(target = %target, dropped = queue.len(), "badge merge detector: the server is no longer configured; its observations are dropped");
                continue;
            }
            attempts.push(async move {
                let (delivered, queue) = deliver_queue(delivery.as_ref(), &target, queue).await;
                ((name, target), delivered, queue)
            });
        }
        for (key, delivered, queue) in futures::future::join_all(attempts).await {
            if delivered > 0 {
                report.delivered += delivered;
                *report.delivered_to.entry(key.1.clone()).or_default() += delivered;
            }
            if !queue.is_empty() {
                report.pending_delivery += queue.len();
                *report.pending_by_target.entry(key.1.clone()).or_default() += queue.len();
                state.pending.insert(key, queue);
            }
        }
    }

    /// Run the detector: a pass at start and every
    /// [`DetectorSettings::candidate_refresh`], a judgment on each
    /// `RemoteChanged` of a watched remote, and a full pass when the
    /// notifications lagged.
    pub fn spawn(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut events = self.service.fetcher().subscribe();
            let mut tick = tokio::time::interval(self.settings.candidate_refresh);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        if let Err(error) = self.pass().await {
                            warn!("badge merge detector: pass failed: {error:#}");
                        }
                    }
                    event = events.recv() => match event {
                        Ok(RepositoryEvent::RemoteChanged(changed)) => {
                            if self.watches(&changed.org_id, &changed.remote_id).await {
                                if let Err(error) = self.judge_changed().await {
                                    warn!("badge merge detector: judgment failed: {error:#}");
                                }
                            }
                        }
                        Ok(RepositoryEvent::RemoteStatusChanged(_)) => {}
                        Err(RecvError::Lagged(_)) => {
                            if let Err(error) = self.pass().await {
                                warn!("badge merge detector: pass failed: {error:#}");
                            }
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        })
    }
}

/// The merge checks' Git reads ([`MergeGit`]) in the fetcher's mirror of a
/// remote, through its read-only [`MirrorReader`], with a checkout of the
/// remote as a transient alternate when one exists (the head of a request
/// pushed only there, and the blobs a blob-less mirror lacks). Patch ids are
/// read with lazy fetching of missing blobs allowed (under the mirror's
/// lock); every other read never reaches the network.
pub struct MirrorGit {
    reader: MirrorReader,
}

impl MirrorGit {
    /// A reader of `reader`'s mirror, with the first of `checkouts` that can
    /// be added as a transient alternate.
    pub fn new(reader: MirrorReader, checkouts: &[PathBuf]) -> Self {
        for checkout in checkouts {
            if let Ok(with) = reader.clone().with_checkout_alternate(checkout) {
                return Self { reader: with };
            }
        }
        Self { reader }
    }

    fn failed(command: &str, error: anyhow::Error) -> GitError {
        GitError::Failed {
            command: command.to_string(),
            status: "error".to_string(),
            stderr: format!("{error:#}"),
        }
    }

    fn checked_ids(ids: &[&str]) -> Result<(), GitError> {
        if ids.iter().all(|id| is_object_id(id)) {
            Ok(())
        } else {
            Err(GitError::Parse {
                command: "mirror".to_string(),
                detail: "not an object id".to_string(),
            })
        }
    }
}

impl MergeGit for MirrorGit {
    fn has_commit(&self, sha: &str) -> Result<bool, GitError> {
        Ok(is_object_id(sha) && self.reader.has_commit(sha))
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, GitError> {
        Self::checked_ids(&[ancestor, descendant])?;
        self.reader
            .is_ancestor(ancestor, descendant)
            .map_err(|error| Self::failed("merge-base", error))
    }

    fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>, GitError> {
        Self::checked_ids(&[a, b])?;
        // `merge-base` exits 1, printing nothing, when the histories share
        // nothing (<https://git-scm.com/docs/git-merge-base>),
        // which the reader reports as a failure with an empty reason. Any
        // other failure (a timeout, a missing object) is an error, so the
        // candidate is judged again at the next pass; neither can make a
        // merge.
        match self.reader.text(&["merge-base", a, b]) {
            Ok(base) => {
                let base = base.lines().next().unwrap_or_default().trim();
                Ok(is_object_id(base).then(|| base.to_string()))
            }
            Err(error)
                if error.downcast_ref::<GitFailure>().is_some_and(|failure| {
                    failure.kind == GitFailureKind::Exited && failure.reason.is_empty()
                }) =>
            {
                Ok(None)
            }
            Err(error) => Err(Self::failed("merge-base", error)),
        }
    }

    fn non_merge_commits(
        &self,
        tip: &str,
        base: &str,
        limit: usize,
    ) -> Result<Vec<String>, GitError> {
        Self::checked_ids(&[tip, base])?;
        let max_count = format!("--max-count={limit}");
        let excluded = format!("^{base}");
        let listing = self
            .reader
            .text(&["rev-list", "--no-merges", &max_count, tip, &excluded])
            .map_err(|error| Self::failed("rev-list", error))?;
        listing
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|sha| {
                if is_object_id(sha) {
                    Ok(sha.to_string())
                } else {
                    Err(GitError::Parse {
                        command: "rev-list".into(),
                        detail: "commit id".into(),
                    })
                }
            })
            .collect()
    }

    /// Each commit's patch as `git diff-tree -p -r -M --root` prints it, read
    /// with `git log --no-walk=unsorted -p` (the reader pipes no input). The
    /// porcelain `log` reads the user's diff settings that the plumbing
    /// `diff-tree` ignores (`diff.noprefix`, `diff.relative`,
    /// `diff.algorithm`, `diff.context`, `diff.interHunkContext`;
    /// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-diffalgorithm>),
    /// so each is named at its default here and no user setting changes the
    /// patch and its id.
    fn patch_ids(&self, commits: &[&str]) -> Result<HashMap<String, String>, GitError> {
        Self::checked_ids(commits)?;
        let reader = self.reader.clone().fetching_missing_objects(true);
        let mut ids = HashMap::new();
        for batch in commits.chunks(PATCH_ID_BATCH) {
            let mut args = vec![
                "log",
                "--no-walk=unsorted",
                "--format=%H",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--no-relative",
                "--diff-algorithm=myers",
                "--unified=3",
                "--inter-hunk-context=0",
                "--ignore-submodules=all",
                "-r",
                "-M",
                "--root",
                "-p",
            ];
            args.extend_from_slice(batch);
            args.push("--");
            let pairs = reader.patch_ids(&args).map_err(|error| Self::failed("log", error))?;
            for (patch, commit) in pairs {
                if !is_object_id(&patch) || !batch.contains(&commit.as_str()) {
                    return Err(GitError::Parse {
                        command: "patch-id".into(),
                        detail: "unexpected output line".into(),
                    });
                }
                ids.insert(commit, patch_id_digest(&patch));
            }
        }
        Ok(ids)
    }

    fn diff_patch_id(&self, from: &str, to: &str) -> Result<Option<String>, GitError> {
        Self::checked_ids(&[from, to])?;
        let pairs = self
            .reader
            .clone()
            .fetching_missing_objects(true)
            .patch_ids(&[
                "diff-tree",
                "--ignore-submodules=all",
                "-r",
                "-M",
                "-p",
                from,
                to,
                "--",
            ])
            .map_err(|error| Self::failed("diff-tree", error))?;
        match pairs.first() {
            None => Ok(None),
            Some((patch, _)) if is_object_id(patch) => Ok(Some(patch_id_digest(patch))),
            Some(_) => Err(GitError::Parse {
                command: "patch-id".into(),
                detail: "unexpected output line".into(),
            }),
        }
    }
}

/// Start the periodic merge detector beside the repository state fetcher
/// `service` on a single-tenant server (the per-user daemon included),
/// reading the sessions of `state`'s store and writing its badge ledger;
/// delivering through the configuration's
/// [`crate::config::ServerConfig::badge_observation_delivery`] when the
/// daemon installed one. `None` on a multi-tenant server (no fetcher runs
/// there, RSF-M2) and on the real-hosted plane, whose ledger is reached
/// through the badge service pool and whose sessions are inspected nowhere
/// on the server.
pub fn start_periodic_merge_detector(
    state: &crate::state::AppState,
    service: &Arc<FetcherService>,
) -> Option<tokio::task::JoinHandle<()>> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        || state.db.has_tenant_transaction_context()
    {
        info!("badge merge detector: not started on a multi-tenant server");
        return None;
    }
    // `None` when the `[badges]` section was refused: only the detector is
    // off (`specs/Configuration.md` § "`[badges]` Section", "Refusal"), and
    // the reader logged the key.
    let Some(settings) = state.config.badge_merge_detector.clone() else {
        warn!(
            "badge merge detector: not started; the [badges] configuration is refused (see the \
             earlier error naming the key)"
        );
        return None;
    };
    let detector = Arc::new(PeriodicMergeDetector::new(
        Arc::clone(&state.background_db),
        state.badge_store_pool().clone(),
        Arc::clone(&state.session_store),
        Arc::clone(service),
        state.config.deployment_mode,
        state.config.badge_observation_delivery.clone(),
        settings,
    ));
    Some(detector.spawn())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetcher_keys_are_digests_of_the_whole_identity() {
        let key = ("user-a".to_string(), "f".repeat(64), "github", 7);
        let digest = fetcher_key(&key);
        assert_eq!(digest.len(), 32);
        assert!(!digest.contains("user-a"));
        assert_eq!(digest, fetcher_key(&key.clone()), "stable");
        for other in [
            ("user-b".to_string(), "f".repeat(64), "github", 7),
            ("user-a".to_string(), "e".repeat(64), "github", 7),
            ("user-a".to_string(), "f".repeat(64), "gitlab", 7),
            ("user-a".to_string(), "f".repeat(64), "github", 70),
        ] {
            assert_ne!(fetcher_key(&other), digest, "{other:?}");
        }
    }

    /// 256 observations of SHA-256 heads with the longest numbers do not fit
    /// the route's 64 KiB body, so a delivery halves the batch until it
    /// does (a body the server refuses would block the queue for good);
    /// 256 of the usual size are sent at once, and one is always sent.
    #[test]
    fn a_delivery_batch_is_halved_until_it_fits_the_route_limit() {
        use ah_rest_api_contract::{BadgeForgeKind, BadgeMergeEvidence};
        let wide = BadgeMergeObservation {
            repo_fingerprint: "a".repeat(64),
            forge_kind: BadgeForgeKind::Github,
            pr_number: u64::MAX,
            head_sha: "b".repeat(64),
            evidence: BadgeMergeEvidence::CombinedPatchId,
            timestamp: u64::MAX,
        };
        let pending = vec![wide.clone(); MAX_BADGE_OBSERVATIONS + 10];
        let whole = BadgeObservationsRequest {
            observations: pending[..MAX_BADGE_OBSERVATIONS].to_vec(),
        };
        assert!(
            serde_json::to_vec(&whole).expect("json").len() > MAX_BADGE_OBSERVATIONS_BODY_BYTES,
            "256 wide observations exceed the route's limit"
        );
        let batch = next_delivery(&pending);
        assert!(
            serde_json::to_vec(&batch).expect("json").len() <= MAX_BADGE_OBSERVATIONS_BODY_BYTES
        );
        assert_eq!(batch.observations.len(), MAX_BADGE_OBSERVATIONS / 2);
        assert_eq!(
            batch.observations[..],
            pending[..MAX_BADGE_OBSERVATIONS / 2]
        );

        let narrow = BadgeMergeObservation {
            pr_number: 7,
            head_sha: "b".repeat(40),
            evidence: BadgeMergeEvidence::Ancestor,
            timestamp: 1_795_341_600,
            ..wide
        };
        assert_eq!(
            next_delivery(&vec![narrow.clone(); MAX_BADGE_OBSERVATIONS + 1])
                .observations
                .len(),
            MAX_BADGE_OBSERVATIONS
        );
        assert_eq!(next_delivery(&[narrow]).observations.len(), 1);
    }

    #[test]
    fn model_timestamps_parse_in_both_spellings() {
        assert_eq!(unix_seconds("2026-11-22T10:00:00Z"), Some(1_795_341_600));
        assert_eq!(unix_seconds("2026-11-22 10:00:00"), Some(1_795_341_600));
        assert_eq!(unix_seconds("2026-11-22 10:00:00.250"), Some(1_795_341_600));
        assert_eq!(unix_seconds("yesterday"), None);
    }
}
