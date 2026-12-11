// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **two-phase claim** of a reader that writes a session's events into
//! its agent's own stream on the substrate's behalf
//! (`specs/Agent-Notification-Channel.md` § "Active Proxy delivery" and § "TUI
//! injection").
//!
//! Such a reader only knows it has somewhere to put events once it holds a
//! boundary — a structured-item boundary in a response for the Active Proxy
//! note (milestone M5), a prompt boundary in the agent's TUI for TUI injection
//! (milestone M6) — and an event it could not place must stay queued. So it
//! never drains in one shot:
//!
//! 1. **peek** — read the next batch without consuming it, starting after its
//!    own position and after what the readers in its `floors` delivered;
//! 2. **claim** — move its position from the one the peek read to the batch's
//!    last event by compare-and-set, refused while the session's own monitor
//!    is attached, once that monitor has delivered past the batch's start, or
//!    once a reader in its `competing` list has
//!    (`AgentEventQueue::claim_unless_delivered_elsewhere`);
//! 3. deliver, and **release** the claim (the same compare-and-set, backwards)
//!    when delivery did not happen.
//!
//! [`InjectionClaimer`] runs those phases on either route a reader can have:
//! the daemon database directly ([`InjectionRoute::Database`]), or a drain
//! endpoint bound outside a sandbox that denies the reader the database write
//! ([`InjectionRoute::Endpoint`], [`crate::drain_endpoint`]), whose trusted side
//! runs the same three phases. A database the claimer cannot open, or a
//! session that is not recorded, is "nothing to deliver", never an error the
//! reader must surface to the agent.

use std::path::{Path, PathBuf};

use ah_domain_types::notification_notice::AgentNotice;

use crate::AdmissionAllowlist;
use crate::agent_event::EventId;
use crate::agent_event_queue::{AgentEventQueue, BatchClaim, ClaimOutcome};
use crate::agent_session_records::{
    AgentSessionRecords, DatabaseAgentSessionRecords, ResolvedAgentSession,
};
use crate::drain_endpoint::{
    ClaimAnswer, DrainClientError, DrainOp, DrainRequest, DrainResponse, exchange, notice_of,
};
use crate::store::NotificationStore;

/// A session's queue, looked up within its organization.
pub enum SessionQueueLookup {
    /// The database file does not exist, so there is no queue.
    NoDatabase,
    /// No session of that id is recorded in the organization.
    NoSuchSession,
    /// The queue, the session as its record spells it, and the store's pool
    /// (for the monitor's presence rows).
    Found {
        /// A queue that appends nothing (its allowlist is empty).
        queue: AgentEventQueue,
        /// The session, resolved within the organization.
        target: ResolvedAgentSession,
        /// The pool of the database the queue is in.
        pool: crate::queue_pool::QueuePool,
    },
}

/// Why a session's queue could not be looked up.
#[derive(Debug, thiserror::Error)]
pub enum SessionQueueError {
    /// The notification store at the database could not be opened.
    #[error("could not open the notification store at {database}: {source}")]
    Open {
        /// The database.
        database: PathBuf,
        /// Why.
        source: crate::store::StoreError,
    },
    /// The session record could not be read.
    #[error("could not resolve the session record: {0}")]
    Resolve(#[from] crate::agent_session_records::SessionRecordError),
    /// On a hub whose queue is in PostgreSQL, the daemon did not resolve the
    /// session (none answering, a refusal, a failure); the file holds no
    /// queue there and is not read.
    #[error("the daemon could not resolve the session: {0}")]
    Daemon(#[from] crate::agent_event_queue::QueueError),
}

/// Open the store at `database` and resolve `session_id` within `org_id`: the
/// one resolution every drain, every phase of a two-phase claim and every
/// monitor record uses, so none of them can disagree about scoping.
///
/// A missing file is [`SessionQueueLookup::NoDatabase`]: nothing is conjured.
/// The store is migrated idempotently, as the producers' path does, because a
/// reader writes its position and may be the first writer on a database an
/// older binary created.
pub async fn open_session_queue(
    database: &Path,
    org_id: &str,
    session_id: &str,
) -> Result<SessionQueueLookup, SessionQueueError> {
    if !database.exists() {
        return Ok(SessionQueueLookup::NoDatabase);
    }
    let pool = open_store(database).await?;
    resolve_session_queue_in(pool, org_id, session_id).await
}

/// Open (and migrate) the notification store at an existing `database`.
async fn open_store(database: &Path) -> Result<sqlx::SqlitePool, SessionQueueError> {
    let store = NotificationStore::open_at_url(&format!("sqlite:{}", database.display()))
        .await
        .map_err(|source| SessionQueueError::Open {
            database: database.to_path_buf(),
            source,
        })?;
    Ok(store.pool().clone())
}

/// Resolve `session_id` within `org_id` in the store behind `pool`: the
/// resolution [`open_session_queue`] makes once the file is open, for a caller
/// that already holds the store's pool (the daemon's session-queue route,
/// `crate::session_reader`).
///
/// # Errors
///
/// [`SessionQueueError::Resolve`] when the session record cannot be read.
pub async fn resolve_session_queue_in(
    pool: impl Into<crate::queue_pool::QueuePool>,
    org_id: &str,
    session_id: &str,
) -> Result<SessionQueueLookup, SessionQueueError> {
    let pool = pool.into();
    let records = DatabaseAgentSessionRecords::new(pool.clone());
    let Some(target) = records.resolve_within_org(org_id, session_id).await? else {
        return Ok(SessionQueueLookup::NoSuchSession);
    };
    // A reader appends nothing; an empty allowlist makes that structural.
    Ok(SessionQueueLookup::Found {
        queue: AgentEventQueue::new(pool.clone(), AdmissionAllowlist::new()),
        target,
        pool,
    })
}

/// Which reader a claimer claims for, and how it stands relative to the other
/// readers that deliver into the same agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InjectionReader {
    /// The reader's own name (`tui-inject`, `proxy-inject`).
    pub reader: &'static str,
    /// The readers whose deliveries a batch skips. Each of them except the
    /// monitor's delivery row also refuses a claim once it has moved past the
    /// batch's start (the monitor's row always does).
    pub floors: &'static [&'static str],
    /// The most events one batch holds.
    pub batch: usize,
    /// Claims for the idle backstop ([`BatchClaim::backstop`]): the
    /// session's monitor does not refuse them.
    pub backstop: bool,
}

/// Where a claimer claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectionRoute {
    /// The daemon database, which this process can write.
    Database {
        /// The database.
        database: PathBuf,
        /// The organization the session is resolved within.
        org_id: String,
        /// The session.
        session_id: String,
    },
    /// A drain endpoint bound for this reader of this session outside the
    /// sandbox this process runs in.
    Endpoint(PathBuf),
}

impl InjectionRoute {
    /// `database` or `endpoint`, for logs and audit records.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Database { .. } => "database",
            Self::Endpoint(_) => "endpoint",
        }
    }
}

/// A batch a peek showed, not yet claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeekedBatch {
    /// The reader's position the batch was read from.
    pub cursor: EventId,
    /// Where the batch starts (after the floors).
    pub start: EventId,
    /// The events, oldest first, as every reader renders them.
    pub notices: Vec<AgentNotice>,
    /// How many further events wait beyond this batch.
    pub remaining: usize,
}

impl PeekedBatch {
    /// The batch's last event id: where a claim of the whole batch moves the
    /// reader's position.
    pub fn last(&self) -> EventId {
        self.notices.last().map_or(self.start, |notice| notice.id)
    }
}

/// Why a peek produced no batch to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeekFailure {
    /// The endpoint could not be reached; a caller may fall back to the
    /// database.
    Unreachable(String),
    /// The queue could not be read, or the endpoint refused; nothing this
    /// time.
    Failed(String),
}

/// What a claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InjectionClaim {
    /// The reader owns the batch: deliver it, or release it.
    Claimed,
    /// Another claimant, or a reader in the floors, moved first; nothing was
    /// claimed and a fresh peek shows what is left.
    Lost,
    /// The session's own monitor is attached and delivers the events.
    MonitorAttached,
    /// The claim was refused or failed and committed nothing.
    NotClaimed(String),
    /// The endpoint did not answer: the claim may have been granted. The
    /// caller releases it, which undoes it if it was.
    Unknown(String),
}

/// The two phases (and the release) of one reader of one session's queue.
///
/// On the database route the store is opened (and migrated) once the database
/// exists, and kept; the session is looked up in it until it is recorded, then
/// kept too. A reader that peeks whenever its boundary is free does not reopen
/// the database every time.
#[derive(Clone)]
pub struct InjectionClaimer {
    reader: InjectionReader,
    route: InjectionRoute,
    cache: std::sync::Arc<tokio::sync::Mutex<DatabaseCache>>,
    /// When set, the claim and cursor moves on the database route go to the
    /// daemon that owns the file ([`crate::queue_forward`]).
    forwarder: Option<std::sync::Arc<dyn crate::queue_forward::QueueWriteForwarder>>,
}

/// What the database route keeps between phases.
#[derive(Default)]
struct DatabaseCache {
    pool: Option<sqlx::SqlitePool>,
    found: Option<(AgentEventQueue, ResolvedAgentSession)>,
}

impl std::fmt::Debug for InjectionClaimer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InjectionClaimer")
            .field("reader", &self.reader)
            .field("route", &self.route)
            .finish_non_exhaustive()
    }
}

impl InjectionClaimer {
    /// A claimer for `reader` on `route`.
    pub fn new(reader: InjectionReader, route: InjectionRoute) -> Self {
        Self {
            reader,
            route,
            cache: std::sync::Arc::default(),
            forwarder: None,
        }
    }

    /// Make the claims and cursor moves of the database route through
    /// `forwarder` (the daemon that owns the file), writing directly only when
    /// it is unavailable.
    #[must_use]
    pub fn with_forwarder(
        mut self,
        forwarder: std::sync::Arc<dyn crate::queue_forward::QueueWriteForwarder>,
    ) -> Self {
        self.forwarder = Some(forwarder);
        self
    }

    /// Whether the database route hands its claims to the daemon
    /// ([`Self::with_forwarder`]); asserted by the call sites' tests.
    pub fn has_forwarder(&self) -> bool {
        self.forwarder.is_some()
    }

    /// The session's queue on the database route: `Ok(None)` while there is
    /// no database or no such session (looked up again next time).
    async fn database_queue(
        &self,
        database: &Path,
        org_id: &str,
        session_id: &str,
    ) -> Result<Option<(AgentEventQueue, ResolvedAgentSession)>, SessionQueueError> {
        let mut cache = self.cache.lock().await;
        if let Some(found) = cache.found.as_ref() {
            return Ok(Some(found.clone()));
        }
        // A hub whose queue is in PostgreSQL (by the queue-location marker,
        // failing closed when it cannot be read): the daemon resolves the
        // session and performs every phase; the file holds no queue there and
        // is never opened (`specs/Agent-Notification-Channel.md` § "The
        // queue-location marker").
        if !crate::queue_location::holds_the_queue(database) {
            let Some(forwarder) = self.forwarder.clone() else {
                return Err(crate::agent_event_queue::no_direct_route().into());
            };
            let Some(target) = crate::queue_forward::resolve_through_daemon(
                forwarder.as_ref(),
                org_id,
                session_id,
            )
            .await?
            else {
                return Ok(None);
            };
            let queue = AgentEventQueue::forward_only(forwarder);
            cache.found = Some((queue.clone(), target.clone()));
            return Ok(Some((queue, target)));
        }
        let pool = match cache.pool.as_ref() {
            Some(pool) => pool.clone(),
            None => {
                if !database.exists() {
                    return Ok(None);
                }
                let pool = open_store(database).await?;
                cache.pool = Some(pool.clone());
                pool
            }
        };
        match resolve_session_queue_in(pool, org_id, session_id).await? {
            SessionQueueLookup::Found { queue, target, .. } => {
                let queue = match &self.forwarder {
                    Some(forwarder) => queue.with_forwarder(forwarder.clone()),
                    None => queue,
                };
                cache.found = Some((queue.clone(), target.clone()));
                Ok(Some((queue, target)))
            }
            SessionQueueLookup::NoDatabase | SessionQueueLookup::NoSuchSession => Ok(None),
        }
    }

    /// The route it claims on.
    pub fn route(&self) -> &InjectionRoute {
        &self.route
    }

    /// The reader it claims for.
    pub fn reader(&self) -> InjectionReader {
        self.reader
    }

    /// Phase one: the next batch, not consumed; `Ok(None)` when there is
    /// nothing to deliver (an empty queue, no database, no such session).
    pub async fn peek(&self) -> Result<Option<PeekedBatch>, PeekFailure> {
        match &self.route {
            InjectionRoute::Database {
                database,
                org_id,
                session_id,
            } => {
                let (queue, target) = match self.database_queue(database, org_id, session_id).await
                {
                    Ok(Some(found)) => found,
                    Ok(None) => return Ok(None),
                    Err(error) => return Err(PeekFailure::Failed(error.to_string())),
                };
                let peek = queue
                    .peek_for_reader_above(
                        &target.org_id,
                        &target.session_id,
                        self.reader.reader,
                        self.reader.floors,
                        self.reader.batch,
                    )
                    .await
                    .map_err(|error| {
                        PeekFailure::Failed(format!("the session queue cannot be read: {error}"))
                    })?;
                Ok((!peek.events.is_empty()).then(|| PeekedBatch {
                    cursor: peek.cursor,
                    start: peek.start,
                    notices: peek.events.iter().map(notice_of).collect(),
                    remaining: peek.remaining,
                }))
            }
            InjectionRoute::Endpoint(endpoint) => {
                match exchange(endpoint, &DrainRequest::phase(DrainOp::Peek, None, None)).await {
                    Ok(DrainResponse::Peeked {
                        cursor,
                        start,
                        notices,
                        remaining,
                        ..
                    }) => Ok((!notices.is_empty()).then_some(PeekedBatch {
                        cursor,
                        start,
                        notices,
                        remaining,
                    })),
                    Ok(other) => Err(PeekFailure::Failed(format!(
                        "the drain endpoint did not answer the peek with a batch: {other:?}"
                    ))),
                    Err(error @ DrainClientError::Unreachable { .. }) => {
                        Err(PeekFailure::Unreachable(error.to_string()))
                    }
                    Err(error) => Err(PeekFailure::Failed(format!(
                        "the drain endpoint did not answer the peek: {error}"
                    ))),
                }
            }
        }
    }

    /// Phase two: take the whole of `batch`.
    pub async fn claim(&self, batch: &PeekedBatch) -> InjectionClaim {
        let claim = BatchClaim {
            expected: batch.cursor,
            start: batch.start,
            to: batch.last(),
            backstop: self.reader.backstop,
        };
        match &self.route {
            InjectionRoute::Database {
                database,
                org_id,
                session_id,
            } => {
                let (queue, target) = match self.database_queue(database, org_id, session_id).await
                {
                    Ok(Some(found)) => found,
                    Ok(None) => {
                        return InjectionClaim::NotClaimed(
                            "the session is no longer recorded".to_string(),
                        );
                    }
                    Err(error) => return InjectionClaim::NotClaimed(error.to_string()),
                };
                // The monitor's delivery row is always checked by the claim
                // itself; every other floor competes.
                let competing: Vec<&str> = self
                    .reader
                    .floors
                    .iter()
                    .copied()
                    .filter(|floor| *floor != crate::MONITOR_DELIVERED_READER)
                    .collect();
                match queue
                    .claim_unless_delivered_elsewhere(
                        &target.org_id,
                        &target.session_id,
                        self.reader.reader,
                        claim,
                        &competing,
                        chrono::Utc::now(),
                    )
                    .await
                {
                    Ok(ClaimOutcome::Claimed) => InjectionClaim::Claimed,
                    Ok(ClaimOutcome::Lost) => InjectionClaim::Lost,
                    Ok(ClaimOutcome::MonitorAttached) => InjectionClaim::MonitorAttached,
                    // A failed write transaction committed nothing.
                    Err(error) => InjectionClaim::NotClaimed(format!(
                        "cannot claim the session's queued events (is the database read-only \
                         here?): {error}"
                    )),
                }
            }
            InjectionRoute::Endpoint(endpoint) => {
                let request =
                    DrainRequest::phase(DrainOp::Claim, Some(claim.expected), Some(claim.to));
                match exchange(endpoint, &request).await {
                    Ok(DrainResponse::Claimed { outcome }) => match outcome {
                        ClaimAnswer::Claimed => InjectionClaim::Claimed,
                        ClaimAnswer::Lost => InjectionClaim::Lost,
                        ClaimAnswer::MonitorAttached => InjectionClaim::MonitorAttached,
                    },
                    Ok(other) => InjectionClaim::NotClaimed(format!(
                        "the drain endpoint refused the claim: {other:?}"
                    )),
                    Err(error) => InjectionClaim::Unknown(format!(
                        "the drain endpoint did not answer the claim: {error}"
                    )),
                }
            }
        }
    }

    /// Give back a claim of `batch` that was not delivered; `true` when the
    /// position moved back. A release of a claim that was never granted
    /// moves nothing.
    pub async fn release(&self, batch: &PeekedBatch) -> bool {
        let (from, to) = (batch.last(), batch.cursor);
        match &self.route {
            InjectionRoute::Database {
                database,
                org_id,
                session_id,
            } => match self.database_queue(database, org_id, session_id).await {
                Ok(Some((queue, target))) => queue
                    .advance_reader_cursor(
                        &target.org_id,
                        &target.session_id,
                        self.reader.reader,
                        from,
                        to,
                    )
                    .await
                    .unwrap_or(false),
                _ => false,
            },
            InjectionRoute::Endpoint(endpoint) => matches!(
                exchange(
                    endpoint,
                    &DrainRequest::phase(DrainOp::Release, Some(from), Some(to))
                )
                .await,
                Ok(DrainResponse::Released { released: true })
            ),
        }
    }
}
