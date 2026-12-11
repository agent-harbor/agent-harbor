// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's side of the Fleet Balance remedies
//! (`specs/Fleet-Balance/Remedies.md`; milestone FBAL-M4): the remedy
//! records of an organization in the database ([`ah_local_db::FleetRemedies`]),
//! changed only through the balance model's lifecycle
//! ([`ah_fleet_balance::remedies::lifecycle::apply`]), and the stream of
//! their changes that the fleet event stream sends as `remedy` events
//! ([`RemedyEvents`]).
//!
//! The store keeps each record as the contract's JSON
//! ([`ah_rest_api_contract::fleet_remedies::Remedy`]) beside the columns it
//! filters by; this module converts both ways and refuses a stored document
//! that does not read back, rather than serving a guess.
//!
//! Every operation runs in one tenant transaction of the remedy's
//! organization ([`ah_local_db::Database::begin_tenant_tx`]), so on a hosted
//! PostgreSQL the forced tenant floor applies, and a lifecycle step is a
//! compare-and-swap ([`ah_local_db::FleetRemedies::modify`]): of two
//! concurrent steps on one record, only the first is stored; the second
//! reads [`RemedyError::Stale`].
//!
//! No remedy kind generates records yet (each is a later plan); the tests
//! seed them through [`insert`].

use ah_fleet_balance::remedies::lifecycle::{ApplyRefused, RemedyEvent, apply};
use ah_local_db::{
    Database, FleetRemedies, RemedyInserted, RemedyListFilter, RemedyModified, RemedyRow,
    RemedySnooze,
};
use ah_rest_api_contract::fleet_remedies::{Remedy, RemedyQuery, RemedyStatus};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use tokio::sync::broadcast;

/// How many remedy changes a slow subscriber may fall behind before it
/// misses some (it then reads the records again; remedies change rarely).
const EVENT_CAPACITY: usize = 256;

/// One stored remedy change, for the fleet event stream.
#[derive(Debug, Clone, PartialEq)]
pub struct RemedyChange {
    /// The remedy's organization; a stream forwards only its own.
    pub org_id: String,
    /// The record after the change.
    pub remedy: Remedy,
}

/// The remedy changes of every organization, as they are stored. Cheap to
/// clone; every clone publishes to the same subscribers.
#[derive(Debug, Clone)]
pub struct RemedyEvents {
    sender: broadcast::Sender<RemedyChange>,
}

impl Default for RemedyEvents {
    fn default() -> Self {
        let (sender, _) = broadcast::channel(EVENT_CAPACITY);
        Self { sender }
    }
}

impl RemedyEvents {
    /// A receiver of every change published from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<RemedyChange> {
        self.sender.subscribe()
    }

    /// Publishes a stored change. With no subscriber it is dropped, which is
    /// fine: a client that connects later reads the records.
    pub fn publish(&self, org_id: &str, remedy: &Remedy) {
        let _ = self.sender.send(RemedyChange {
            org_id: org_id.to_string(),
            remedy: remedy.clone(),
        });
    }
}

/// Why a remedy operation failed.
#[derive(Debug, thiserror::Error)]
pub enum RemedyError {
    /// The database failed.
    #[error("remedy store: {0}")]
    Database(#[from] ah_local_db::Error),
    /// A stored document does not read as a remedy, or a record does not
    /// serialize.
    #[error("remedy {id}: {detail}")]
    Corrupt {
        /// The record.
        id: String,
        /// What is wrong.
        detail: String,
    },
    /// The organization has no remedy of this id.
    #[error("no remedy {0}")]
    NotFound(String),
    /// The record changed while the step was computed; nothing changed.
    #[error("remedy {0} changed meanwhile; read it again")]
    Stale(String),
    /// The lifecycle refused the step.
    #[error(transparent)]
    Refused(#[from] ApplyRefused),
    /// The record already exists.
    #[error("remedy {0} already exists")]
    Exists(String),
}

/// The text form of a time in the store: RFC 3339, UTC, microseconds, so
/// every stored time has one spelling.
pub(crate) fn stored_time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// The store's row of `remedy`, ranked at `offer_rank`.
fn to_row(remedy: &Remedy, offer_rank: Option<i64>) -> Result<RemedyRow, RemedyError> {
    let document = serde_json::to_string(remedy).map_err(|error| RemedyError::Corrupt {
        id: remedy.id.to_string(),
        detail: format!("does not serialize: {error}"),
    })?;
    Ok(RemedyRow {
        id: remedy.id.to_string(),
        kind: remedy.kind.as_str().to_string(),
        action: remedy.action.clone(),
        pool: remedy.pool.clone(),
        status: remedy.status.as_str().to_string(),
        offer_rank,
        document,
        created_at: stored_time(remedy.created_at),
        updated_at: stored_time(remedy.updated_at),
    })
}

/// The remedy a stored row holds. Its copied columns must agree with the
/// document: a row that disagrees was written by something other than this
/// module and is refused.
fn from_row(row: &RemedyRow) -> Result<Remedy, RemedyError> {
    let corrupt = |detail: String| RemedyError::Corrupt {
        id: row.id.clone(),
        detail,
    };
    let remedy: Remedy = serde_json::from_str(&row.document)
        .map_err(|error| corrupt(format!("does not read as a remedy: {error}")))?;
    let agrees = remedy.id.as_str() == row.id
        && remedy.kind.as_str() == row.kind
        && remedy.action == row.action
        && remedy.pool == row.pool
        && remedy.status.as_str() == row.status;
    if !agrees {
        return Err(corrupt(
            "its columns disagree with its document".to_string(),
        ));
    }
    Ok(remedy)
}

/// Stores a new record of `org_id`, ranked at `offer_rank`, and publishes
/// it. The record must be valid (`Remedy::validate`).
pub async fn insert(
    db: &Database,
    events: &RemedyEvents,
    org_id: &str,
    remedy: &Remedy,
    offer_rank: Option<i64>,
) -> Result<(), RemedyError> {
    remedy.validate().map_err(|error| RemedyError::Corrupt {
        id: remedy.id.to_string(),
        detail: error.to_string(),
    })?;
    let row = to_row(remedy, offer_rank)?;
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let inserted = FleetRemedies::insert(tx.as_mut(), org_id, &row).await?;
    if inserted == RemedyInserted::IdTaken {
        return Err(RemedyError::Exists(row.id));
    }
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    events.publish(org_id, remedy);
    Ok(())
}

/// The remedies of `org_id` that `query` selects, in rank order.
pub async fn list(
    db: &Database,
    org_id: &str,
    query: &RemedyQuery,
) -> Result<Vec<Remedy>, RemedyError> {
    let filter = RemedyListFilter {
        status: query.status.map(|status| status.as_str().to_string()),
        kind: query.kind.map(|kind| kind.as_str().to_string()),
    };
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let rows = FleetRemedies::list(tx.as_mut(), org_id, &filter).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    rows.iter().map(from_row).collect()
}

/// The remedy `id` of `org_id`.
pub async fn get(db: &Database, org_id: &str, id: &str) -> Result<Option<Remedy>, RemedyError> {
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let row = FleetRemedies::find(tx.as_mut(), org_id, id).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    row.as_ref().map(from_row).transpose()
}

/// Applies `event` at `now` to the remedy `id` of `org_id` through the
/// lifecycle, stores it (compare-and-swap) and publishes it. A refused step
/// changes nothing.
pub async fn apply_event(
    db: &Database,
    events: &RemedyEvents,
    org_id: &str,
    id: &str,
    event: &RemedyEvent,
    now: DateTime<Utc>,
) -> Result<Remedy, RemedyError> {
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let remedy = step(tx.as_mut(), org_id, id, event, now).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    events.publish(org_id, &remedy);
    Ok(remedy)
}

/// One lifecycle step inside the caller's transaction.
async fn step(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    id: &str,
    event: &RemedyEvent,
    now: DateTime<Utc>,
) -> Result<Remedy, RemedyError> {
    let modified = FleetRemedies::modify(conn, org_id, id, |row| {
        let mut remedy = from_row(&row)?;
        apply(&mut remedy, event, now)?;
        to_row(&remedy, rank_after(row.offer_rank, remedy.status))
    })
    .await?;
    match modified {
        RemedyModified::Stored(row) => from_row(&row),
        RemedyModified::NotFound => Err(RemedyError::NotFound(id.to_string())),
        RemedyModified::Stale => Err(RemedyError::Stale(id.to_string())),
        RemedyModified::Refused(error) => Err(error),
    }
}

/// The rank a record keeps after a step: its place among the offers while
/// it is proposed or offered, none once it is past them.
fn rank_after(offer_rank: Option<i64>, status: RemedyStatus) -> Option<i64> {
    match status {
        RemedyStatus::Proposed | RemedyStatus::Offered => offer_rank,
        _ => None,
    }
}

/// What a dismissal asks for (Remedies.md § Delivery).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dismissal {
    /// How long the same action stays unoffered for the same pool.
    pub snooze: Duration,
    /// "Don't suggest this again": also record a standing rule.
    pub rule: bool,
    /// Who dismissed it: the snooze's `dismissed_by` and the rule's
    /// `created_by`.
    pub by: String,
}

/// Dismisses the remedy `id` of `org_id` at `now` (`POST …/dismiss`): an
/// offered remedy is dismissed, one in progress or waiting on a person is
/// declined (Remedies.md § Lifecycle; both end `dismissed`), and the
/// action is snoozed for the pool, or ruled out by a standing rule, in the
/// same transaction. Other statuses are refused by the lifecycle.
pub async fn dismiss(
    db: &Database,
    events: &RemedyEvents,
    org_id: &str,
    id: &str,
    dismissal: &Dismissal,
    now: DateTime<Utc>,
) -> Result<Remedy, RemedyError> {
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let current = FleetRemedies::find(tx.as_mut(), org_id, id)
        .await?
        .ok_or_else(|| RemedyError::NotFound(id.to_string()))?;
    let current = from_row(&current)?;
    let event = match current.status {
        RemedyStatus::InProgress | RemedyStatus::WaitingOnPerson => RemedyEvent::Declined,
        _ => RemedyEvent::Dismissed,
    };
    let remedy = step(tx.as_mut(), org_id, id, &event, now).await?;
    FleetRemedies::snooze(
        tx.as_mut(),
        org_id,
        &RemedySnooze {
            pool: remedy.pool.clone(),
            action: remedy.action.clone(),
            snoozed_until: stored_time(now + dismissal.snooze),
            remedy_id: remedy.id.to_string(),
            dismissed_by: dismissal.by.clone(),
        },
    )
    .await?;
    if dismissal.rule {
        FleetRemedies::add_rule(
            tx.as_mut(),
            org_id,
            &remedy.pool,
            &remedy.action,
            &dismissal.by,
            &stored_time(now),
        )
        .await?;
    }
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    events.publish(org_id, &remedy);
    Ok(remedy)
}
