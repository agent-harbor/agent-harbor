// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proposal store: write-gated connector proposals in the server's
//! database (`specs/Department-SaaS-Connectors.md` § Approval Proposals, "The
//! proposal store is what runs"; operator decision A of 2026-11-08).
//!
//! A proposal is an [`ah_extensions::proposal::ProposalRecord`]; its decision
//! and claim state machine is that type's ([`ProposalRecord::decide`],
//! [`ProposalRecord::begin_execution`], [`ProposalRecord::record_execution`]).
//! This module runs that state machine over `ah_local_db`'s
//! [`ConnectorProposalStore`] so every transition is a database
//! compare-and-swap, on SQLite and PostgreSQL alike:
//!
//! - [`ProposalStore::update`] reads the proposal, applies the caller's
//!   transition and writes it only if the row still has the revision read;
//!   when another writer got there first it reads again and re-applies the
//!   transition to what that writer left, so of two concurrent approvals
//!   exactly one claims the effect and the other finds the proposal decided.
//!   A transition that takes an execution claim logs the claim in the effect
//!   log in the same transaction.
//! - [`ProposalStore::record_execution`] records an effect's outcome only for
//!   the executor holding the live claim: the write is conditioned on the
//!   claim token in the database as well as in the record. An executor whose
//!   claim a later approval took over gets
//!   [`ExecutionClaimError::StaleClaim`], and its outcome is kept, superseded,
//!   in its own effect-log row.
//!
//! The rows of one organization only ([`ProposalStore::new`]). Nothing here
//! is cached: a restarted server reads every proposal, claim and outcome back
//! from the database.

use ah_extensions::proposal::{
    Approver, ExecutionClaimError, ExecutionState, PROPOSAL_SCHEMA, ProposalRecord, ProposalStatus,
    is_proposal_id, rfc3339,
};
use ah_local_db::{
    ConnectorProposalEffect, ConnectorProposalFilter, ConnectorProposalRow, ConnectorProposalStore,
    Database, EffectOutcome, NewEffectClaim, ProposalOutcomeWrite,
};
use chrono::Utc;

/// How many times one transition is re-applied after losing a
/// compare-and-swap before it gives up. Each loss means another writer
/// changed the proposal, and a proposal changes a bounded number of times
/// (a decision, a few claims and outcomes), so reaching this is not contention
/// but a defect.
const MAX_SWAP_ATTEMPTS: usize = 64;

/// Why a proposal store operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ProposalStoreError {
    /// The id is not a proposal id.
    #[error("'{0}' is not a proposal id")]
    InvalidId(String),
    /// No such proposal in this organization.
    #[error("proposal {0} does not exist")]
    NotFound(String),
    /// A proposal with this id exists.
    #[error("proposal {0} already exists")]
    Exists(String),
    /// The stored row is not a valid proposal: its document does not parse,
    /// names another id or schema, or disagrees with the row's own state
    /// columns.
    #[error("the stored proposal {id} is not a valid proposal record: {reason}")]
    Corrupt {
        /// The proposal.
        id: String,
        /// Why.
        reason: String,
    },
    /// An execution state that is not an outcome (`not_started`,
    /// `executing`) was offered as one.
    #[error("'{0}' is not the outcome of an execution")]
    NotAnOutcome(&'static str),
    /// The transition kept losing its compare-and-swap.
    #[error("proposal {0} kept changing while it was being updated")]
    Contended(String),
    /// The database refused.
    #[error("the proposal store failed: {0}")]
    Database(#[from] ah_local_db::Error),
}

/// One organization's write-gated connector proposals.
#[derive(Clone)]
pub struct ProposalStore {
    db: Database,
    org_id: String,
}

impl ProposalStore {
    /// The proposals of `org_id` in `db`.
    pub fn new(db: &Database, org_id: impl Into<String>) -> Self {
        Self {
            db: db.clone(),
            org_id: org_id.into(),
        }
    }

    fn rows(&self) -> ConnectorProposalStore<'_> {
        ConnectorProposalStore::new(self.db.pool(), &self.org_id)
    }

    /// The row that stores `record` at `revision`.
    fn to_row(
        &self,
        record: &ProposalRecord,
        revision: i64,
    ) -> Result<ConnectorProposalRow, ProposalStoreError> {
        let document =
            serde_json::to_string(record).map_err(|err| ProposalStoreError::Corrupt {
                id: record.id.clone(),
                reason: err.to_string(),
            })?;
        Ok(ConnectorProposalRow {
            id: record.id.clone(),
            org_id: self.org_id.clone(),
            session_id: record.session_id.clone(),
            extension: record.extension.clone(),
            department: record.department.clone(),
            tool: record.tool.clone(),
            status: record.status.as_str().to_string(),
            execution_state: record.execution.as_str().to_string(),
            claim_token: record.execution_claim().map(str::to_string),
            revision,
            document,
            created_at: record.created_at.clone(),
            updated_at: rfc3339(Utc::now()),
        })
    }

    /// The record a row stores, checked against the row.
    fn from_row(row: &ConnectorProposalRow) -> Result<ProposalRecord, ProposalStoreError> {
        let corrupt = |reason: String| ProposalStoreError::Corrupt {
            id: row.id.clone(),
            reason,
        };
        let record: ProposalRecord =
            serde_json::from_str(&row.document).map_err(|err| corrupt(err.to_string()))?;
        if record.schema != PROPOSAL_SCHEMA || record.id != row.id {
            return Err(corrupt(
                "the document's schema or id does not match its row".to_string(),
            ));
        }
        if record.status.as_str() != row.status
            || record.execution.as_str() != row.execution_state
            || record.execution_claim() != row.claim_token.as_deref()
        {
            return Err(corrupt(
                "the document's state does not match its row's state columns".to_string(),
            ));
        }
        Ok(record)
    }

    fn check_id(id: &str) -> Result<(), ProposalStoreError> {
        if is_proposal_id(id) {
            Ok(())
        } else {
            Err(ProposalStoreError::InvalidId(id.to_string()))
        }
    }

    async fn read(&self, id: &str) -> Result<(ProposalRecord, i64), ProposalStoreError> {
        Self::check_id(id)?;
        let row = self
            .rows()
            .get(id)
            .await?
            .ok_or_else(|| ProposalStoreError::NotFound(id.to_string()))?;
        Ok((Self::from_row(&row)?, row.revision))
    }

    /// Record a new proposal; refuses an id that exists.
    pub async fn insert(&self, record: &ProposalRecord) -> Result<(), ProposalStoreError> {
        Self::check_id(&record.id)?;
        let mut row = self.to_row(record, 1)?;
        // A new proposal was last changed when it was created.
        row.updated_at = record.created_at.clone();
        if self.rows().insert(&row).await? {
            Ok(())
        } else {
            Err(ProposalStoreError::Exists(record.id.clone()))
        }
    }

    /// One proposal.
    pub async fn get(&self, id: &str) -> Result<ProposalRecord, ProposalStoreError> {
        self.read(id).await.map(|(record, _)| record)
    }

    /// The organization's proposals, oldest first (ids sort by creation),
    /// optionally only those in `status` or of `department`. A stored row that
    /// is not a valid proposal is reported, not skipped silently.
    pub async fn list(
        &self,
        status: Option<ProposalStatus>,
        department: Option<&str>,
    ) -> Result<Vec<Result<ProposalRecord, ProposalStoreError>>, ProposalStoreError> {
        let rows = self
            .rows()
            .list(&ConnectorProposalFilter {
                status: status.map(|status| status.as_str().to_string()),
                department: department.map(str::to_string),
            })
            .await?;
        Ok(rows.iter().map(Self::from_row).collect())
    }

    /// The effect log of one proposal: one entry per execution claim, oldest
    /// first.
    pub async fn effects(
        &self,
        id: &str,
    ) -> Result<Vec<ConnectorProposalEffect>, ProposalStoreError> {
        Self::check_id(id)?;
        Ok(self.rows().effects(id).await?)
    }

    /// Apply one transition to a proposal as a compare-and-swap.
    ///
    /// `change` receives the current record. If it returns `Ok`, the (possibly
    /// modified) record is written, but only if nobody wrote the proposal
    /// since it was read; otherwise the proposal is read again and `change` is
    /// applied again to what the other writer left, so `change` must decide
    /// from the record alone. If it returns `Err`, nothing is written. A
    /// transition that takes a new execution claim (a decision that approves,
    /// or [`ProposalRecord::begin_execution`]) logs it in the effect log in the
    /// same transaction. The outer `Result` is the store's failure, the inner
    /// one `change`'s.
    pub async fn update<T, E>(
        &self,
        id: &str,
        mut change: impl FnMut(&mut ProposalRecord) -> Result<T, E>,
    ) -> Result<Result<T, E>, ProposalStoreError> {
        for _ in 0..MAX_SWAP_ATTEMPTS {
            let (mut record, revision) = self.read(id).await?;
            let claim_before = record.execution_claim().map(str::to_string);
            let value = match change(&mut record) {
                Ok(value) => value,
                Err(err) => return Ok(Err(err)),
            };
            let claim = match &record.execution {
                ExecutionState::Executing {
                    claimed_at,
                    claim,
                    lease_seconds,
                    ..
                } if claim_before.as_deref() != Some(claim.as_str()) => Some(NewEffectClaim {
                    claim_token: claim.clone(),
                    claimed_at: claimed_at.clone(),
                    lease_seconds: *lease_seconds,
                }),
                _ => None,
            };
            let row = self.to_row(&record, revision + 1)?;
            if self.rows().compare_and_swap(&row, revision, claim.as_ref()).await? {
                return Ok(Ok(value));
            }
        }
        Err(ProposalStoreError::Contended(id.to_string()))
    }

    /// Record how the execution claimed under `claim` ended, for the executor
    /// holding that claim, and return the proposal as recorded.
    ///
    /// Refused ([`ExecutionClaimError::StaleClaim`], the proposal unchanged)
    /// unless the effect is still claimed under `claim`: an executor that
    /// outlasted its lease, whose claim a later approval took over, must not
    /// overwrite what the newer claim records. Its outcome is kept in its own
    /// effect-log entry, marked superseded.
    pub async fn record_execution(
        &self,
        id: &str,
        claim: &str,
        state: ExecutionState,
    ) -> Result<Result<ProposalRecord, ExecutionClaimError>, ProposalStoreError> {
        let outcome = effect_outcome(&state)?;
        for _ in 0..MAX_SWAP_ATTEMPTS {
            let (mut record, revision) = self.read(id).await?;
            if let Err(stale) = record.record_execution(claim, state.clone()) {
                self.rows().record_superseded(id, claim, &outcome).await?;
                return Ok(Err(stale));
            }
            let row = self.to_row(&record, revision + 1)?;
            match self.rows().record_outcome(&row, revision, claim, &outcome).await? {
                ProposalOutcomeWrite::Recorded => return Ok(Ok(record)),
                // Another writer changed the proposal since it was read:
                // read again (if that writer took the claim over, the next
                // round finds the claim stale).
                ProposalOutcomeWrite::Conflict => {}
            }
        }
        Err(ProposalStoreError::Contended(id.to_string()))
    }
}

impl ProposalStore {
    /// Reject the approved proposal `id`, whose call the executor holding
    /// `claim` did not send because the capability policy now denies it
    /// ([`ProposalRecord::reject_unsent`]; APR-AREQ10, "Held steps"), and
    /// return the proposal as recorded. The claim's effect-log entry is closed
    /// in the same write, so the log does not show a claim that may still
    /// send: its outcome is `failed` (the effect did not happen; the log's
    /// outcomes are `executed`, `failed` and `ambiguous`), and its result
    /// names [`REJECTED_UNSENT_OUTCOME`], the rejector and the note.
    ///
    /// Refused (the proposal unchanged) unless the effect is still claimed
    /// under `claim`, as [`Self::record_execution`] is; the claim's entry is
    /// then closed as superseded, as that method closes a late outcome.
    pub async fn reject_unsent(
        &self,
        id: &str,
        claim: &str,
        rejector: &Approver,
        note: &str,
    ) -> Result<Result<ProposalRecord, ExecutionClaimError>, ProposalStoreError> {
        let outcome = EffectOutcome {
            outcome: "failed".to_string(),
            result: serde_json::json!({
                "outcome": REJECTED_UNSENT_OUTCOME,
                "subject": rejector.subject,
                "note": note,
            })
            .to_string(),
            recorded_at: rfc3339(Utc::now()),
        };
        for _ in 0..MAX_SWAP_ATTEMPTS {
            let (mut record, revision) = self.read(id).await?;
            if let Err(refused) = record.reject_unsent(claim, rejector, note, Utc::now()) {
                // The claim is no longer the proposal's (a later approval took
                // it over after its lease lapsed): its entry is still closed,
                // superseded, as `record_execution` closes a late outcome, so
                // the log does not show this unsent claim as one that may
                // still send.
                self.rows().record_superseded(id, claim, &outcome).await?;
                return Ok(Err(refused));
            }
            let row = self.to_row(&record, revision + 1)?;
            match self.rows().record_outcome(&row, revision, claim, &outcome).await? {
                ProposalOutcomeWrite::Recorded => return Ok(Ok(record)),
                ProposalOutcomeWrite::Conflict => {}
            }
        }
        Err(ProposalStoreError::Contended(id.to_string()))
    }
}

/// What the effect-log result of a claim says when its call was not sent
/// because the capability policy denied it, and its proposal was rejected
/// ([`ProposalStore::reject_unsent`]).
pub const REJECTED_UNSENT_OUTCOME: &str = "rejected_unsent";

/// The effect-log outcome of an execution that ended as `state`.
fn effect_outcome(state: &ExecutionState) -> Result<EffectOutcome, ProposalStoreError> {
    match state {
        ExecutionState::NotStarted | ExecutionState::Executing { .. } => {
            Err(ProposalStoreError::NotAnOutcome(state.as_str()))
        }
        ExecutionState::Executed { .. }
        | ExecutionState::Failed { .. }
        | ExecutionState::Ambiguous { .. } => Ok(EffectOutcome {
            outcome: state.as_str().to_string(),
            result: serde_json::to_string(state).map_err(|err| ProposalStoreError::Corrupt {
                id: String::new(),
                reason: err.to_string(),
            })?,
            recorded_at: rfc3339(Utc::now()),
        }),
    }
}
