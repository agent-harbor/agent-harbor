// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable, append-only recovery-evidence ledger of a session (Agent
//! Session Supervision §5 "Persistence") and the store's typed records of the
//! continuation races (§5 "Transition and fork evidence", §7.8, SS-14).
//!
//! Every `RecoveryEvidence` the supervisor acts on is stored as its own record
//! of the session (its class, the execution epoch or generation it is about,
//! the identities it names, which the record's own fields carry, and its
//! source) before the action it selects is taken, whether or not that action
//! has an instruction. A supervisor that lost its memory then reads the
//! evidence behind a dormant, blocked, refused or fenced outcome as well as
//! behind a resume.
//!
//! The ledger is append-only by construction: this module offers no update or
//! delete, a replay of the same record returns the stored row, and a different
//! record under the same identity is refused. Rows are validated again when
//! read (`RecoveryEvidence`'s deserializer), so a tampered row is refused
//! rather than acted on. A persisted recovery instruction refers to the
//! evidence record its cause came from
//! ([`RecoveryAttempt::evidence_record_id`](super::RecoveryAttempt)); the
//! instruction is no longer the only copy of that evidence.
//!
//! Database-level triggers that refuse an `UPDATE` or `DELETE` are not used:
//! the migration range check admits no trigger that raises
//! (docs/Database-Migrations.md, "The range check"). On hosted PostgreSQL the
//! table is one of [`super::HOSTED_SESSION_SUPERVISION_LEDGER_TABLES`], whose
//! converged posture grants the request role no `DELETE`.

use super::*;
use ah_domain_types::session_supervision::{
    RecoveryEvidence, RecoveryEvidenceClass, RecoveryEvidenceRecord, StaleContinuationTarget,
};

/// The source a record carries when the store itself observed the evidence
/// in [`SessionObligationStore::commit_terminal`] (SS-14).
pub const COMMIT_TERMINAL_EVIDENCE_SOURCE: &str = "session_obligation_store:commit_terminal";

const RECOVERY_EVIDENCE_SELECT: &str = "evidence_record_id, session_id, record_sequence, \
    evidence_class, execution_epoch, source, evidence_json, recorded_at";

/// One piece of recovery evidence to store before the action it selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRecoveryEvidence {
    /// The caller's stable identity of this observation within the session.
    /// A retry with the same identity and the same content is a replay.
    pub evidence_record_id: String,
    pub session_id: String,
    /// The execution epoch (recovery generation) the evidence is about.
    pub execution_epoch: u64,
    /// Who observed it: the runner manifest, a recorder, a provider query,
    /// the store's terminal write, and so on.
    pub source: String,
    /// The evidence itself; its record names the identities it is about.
    pub evidence: RecoveryEvidence,
}

/// One stored record of the recovery-evidence ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRecoveryEvidence {
    pub evidence_record_id: String,
    pub session_id: String,
    /// The record's position in the session's ledger, from 1.
    pub sequence: u64,
    pub class: RecoveryEvidenceClass,
    pub execution_epoch: u64,
    pub source: String,
    pub evidence: RecoveryEvidence,
    /// Database time when the record was appended.
    pub recorded_at: String,
}

impl StoredRecoveryEvidence {
    fn same_record_as(&self, record: &NewRecoveryEvidence) -> bool {
        self.session_id == record.session_id
            && self.execution_epoch == record.execution_epoch
            && self.source == record.source
            && self.evidence == record.evidence
    }
}

/// The outcome of [`SessionObligationStore::commit_terminal_judged`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalCommit {
    /// The terminal compare-and-swap won.
    Committed,
    /// The swap lost the race (another epoch or claim, or already terminal).
    LostRace,
    /// The terminal evidence was a stale continuation proof (§5 "Transition
    /// and fork evidence", SS-14): a completion proof of a source generation
    /// an open in-place operation fenced, or a proof naming a fork child's
    /// parent. It was refused, closed nothing, and was recorded in the
    /// session's evidence ledger as this record.
    StaleContinuationProof(Box<StoredRecoveryEvidence>),
}

/// The typed record of an open in-place operation that fenced its source
/// generation (§5 `ContinuationSourceFenced`), or `None` when the operation
/// has not fenced it or is a fork.
pub(super) fn fenced_source_evidence(
    stored: &StoredContinuationOperation,
) -> Result<Option<RecoveryEvidence>> {
    let operation = &stored.operation;
    if operation.kind() == ContinuationOperationKind::Fork
        || !operation.evidence().source_epoch_fenced
    {
        return Ok(None);
    }
    RecoveryEvidence::new(RecoveryEvidenceRecord::ContinuationSourceFenced {
        operation_id: operation.operation_id().to_string(),
        fenced_execution_epoch: operation.source_execution_epoch(),
    })
    .map(Some)
    .map_err(|error| Error::generic(format!("fenced source evidence: {error}")))
}

/// The stale-proof record of `proof` presented for `target`, as the store's
/// terminal write records it. Its identity is the operation and the proof,
/// so a retried commit replays the same record.
pub(super) fn stale_proof_record(
    session_id: &str,
    proof: &CompletionProof,
    target: StaleContinuationTarget,
) -> Result<NewRecoveryEvidence> {
    let evidence_record_id = format!(
        "stale-continuation-proof:{}:{}",
        target.operation_id(),
        completion_proof_id(proof)
    );
    let evidence = RecoveryEvidence::new(RecoveryEvidenceRecord::StaleContinuationProof {
        presented: TerminalObservation::CompletionProof {
            proof: proof.clone(),
        },
        presented_for: target,
    })
    .map_err(|error| Error::generic(format!("stale continuation proof evidence: {error}")))?;
    Ok(NewRecoveryEvidence {
        evidence_record_id,
        session_id: session_id.to_string(),
        execution_epoch: completion_proof_epoch(proof),
        source: COMMIT_TERMINAL_EVIDENCE_SOURCE.to_string(),
        evidence,
    })
}

fn completion_proof_id(proof: &CompletionProof) -> &str {
    match proof {
        CompletionProof::ProtocolTerminal { proof_id, .. }
        | CompletionProof::ProviderTerminalJob { proof_id, .. }
        | CompletionProof::NativeFinalResult { proof_id, .. } => proof_id,
    }
}

fn completion_proof_epoch(proof: &CompletionProof) -> u64 {
    match proof {
        CompletionProof::ProtocolTerminal {
            execution_epoch, ..
        }
        | CompletionProof::ProviderTerminalJob {
            execution_epoch, ..
        }
        | CompletionProof::NativeFinalResult {
            execution_epoch, ..
        } => *execution_epoch,
    }
}

/// The refusal [`SessionObligationStore::commit_terminal`] reports for a
/// recorded stale continuation proof. The fork-child wording keeps the
/// identity refusal's text: the proof names no identity the child recorded.
pub(super) fn stale_proof_refusal(stored: &StoredRecoveryEvidence) -> String {
    let RecoveryEvidenceRecord::StaleContinuationProof { presented_for, .. } =
        stored.evidence.record()
    else {
        return format!(
            "terminal evidence refused; recorded as '{}'",
            stored.evidence_record_id
        );
    };
    match presented_for {
        StaleContinuationTarget::SupersededGeneration {
            operation_id,
            superseded_execution_epoch,
        } => format!(
            "continuation operation '{operation_id}' fenced the source generation \
             {superseded_execution_epoch}; its completion is stale and terminal control goes \
             through the operation (recorded as stale continuation proof '{}')",
            stored.evidence_record_id
        ),
        StaleContinuationTarget::ForkChild {
            operation_id,
            child_session_id,
        } => format!(
            "the completion proof names no identity the obligation recorded: it names the \
             parent's identity for fork child '{child_session_id}' of operation \
             '{operation_id}' (recorded as stale continuation proof '{}')",
            stored.evidence_record_id
        ),
    }
}

/// The fork-child target of `proof` presented to the obligation `child`, when
/// `child` is the child of a fork whose parent recorded an identity the proof
/// names (§7.6, SS-14 "Stale completion").
pub(super) async fn fork_child_stale_target_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    child: &SessionObligation,
    proof: &CompletionProof,
) -> Result<Option<StaleContinuationTarget>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {CONTINUATION_SELECT} FROM session_continuation_operations \
             WHERE org_id = {org_bind} AND child_session_id = ? AND operation_kind = 'fork' \
             ORDER BY operation_id"
        ),
    );
    let forks: Vec<StoredContinuationOperation> = sqlx::query(&sql)
        .bind(org_id)
        .bind(&child.session_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(row_to_continuation)
        .collect::<Result<_>>()?;
    for fork in forks {
        let parent_id = fork.operation.source_session_id().to_string();
        let Some(parent) = get_obligation_in_tx(tx, org_id, &parent_id).await? else {
            continue;
        };
        if proof_names_recorded_identity(proof, &parent.native_identities) {
            return Ok(Some(StaleContinuationTarget::ForkChild {
                operation_id: fork.operation.operation_id().to_string(),
                child_session_id: child.session_id.clone(),
            }));
        }
    }
    Ok(None)
}

impl SessionObligationStore {
    /// Store one piece of recovery evidence as its own durable, append-only
    /// record of the session, before the action it selects is taken (§5
    /// "Persistence").
    ///
    /// The session must have an obligation; the record is appended under the
    /// obligation's row lock, so the session's ledger has one order. A replay
    /// of the same record (same identity, epoch, source and evidence) returns
    /// the stored record; a different record under the same identity is
    /// refused with [`Error::Conflict`] and changes nothing. There is no
    /// update or delete.
    pub async fn record_recovery_evidence(
        &self,
        record: &NewRecoveryEvidence,
    ) -> Result<StoredRecoveryEvidence> {
        let (org_id, mut tx) = self.begin_operation().await?;
        if !lock_obligation_in_tx(&mut tx, org_id.as_str(), &record.session_id).await? {
            return Err(Error::generic(format!(
                "session '{}' has no obligation to record recovery evidence for",
                record.session_id
            )));
        }
        let stored = record_recovery_evidence_in_tx(&mut tx, org_id.as_str(), record).await?;
        tx.commit().await?;
        Ok(stored)
    }

    /// Every recovery-evidence record of `session_id`, in ledger order.
    pub async fn list_recovery_evidence(
        &self,
        session_id: &str,
    ) -> Result<Vec<StoredRecoveryEvidence>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let records = list_recovery_evidence_in_tx(&mut tx, org_id.as_str(), session_id).await?;
        tx.commit().await?;
        Ok(records)
    }

    /// The typed record of the source fence of `session_id`'s open in-place
    /// continuation operation, if one fenced the source generation (§5
    /// `ContinuationSourceFenced`, §7.8). While there is one, the end, loss or
    /// disappearance of that generation's execution is no recovery incident:
    /// the supervisor records this evidence and defers to the operation.
    pub async fn continuation_source_fence(
        &self,
        session_id: &str,
    ) -> Result<Option<RecoveryEvidence>> {
        let (org_id, mut tx) = self.begin_operation().await?;
        let mut fenced = None;
        for stored in
            open_in_place_continuations_in_tx(&mut tx, org_id.as_str(), session_id).await?
        {
            if let Some(evidence) = fenced_source_evidence(&stored)? {
                fenced = Some(evidence);
                break;
            }
        }
        tx.commit().await?;
        Ok(fenced)
    }
}

/// Append `record` within a transaction that holds the session obligation's
/// row lock (see [`SessionObligationStore::record_recovery_evidence`]).
pub(super) async fn record_recovery_evidence_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    record: &NewRecoveryEvidence,
) -> Result<StoredRecoveryEvidence> {
    require_non_empty("evidence_record_id", &record.evidence_record_id)?;
    require_non_empty("session_id", &record.session_id)?;
    require_non_empty("source", &record.source)?;
    if let Some(stored) =
        get_recovery_evidence_in_tx(tx, org_id, &record.session_id, &record.evidence_record_id)
            .await?
    {
        if stored.same_record_as(record) {
            return Ok(stored);
        }
        return Err(Error::Conflict(format!(
            "recovery evidence '{}' of session '{}' is already recorded with other content; the \
             ledger is append-only",
            record.evidence_record_id, record.session_id
        )));
    }
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT COALESCE(MAX(record_sequence), 0) AS last_sequence FROM session_recovery_evidence \
             WHERE org_id = {org_bind} AND session_id = ?"
        ),
    );
    let last: i64 = sqlx::query(&sql)
        .bind(org_id)
        .bind(&record.session_id)
        .fetch_one(&mut **tx)
        .await?
        .try_get("last_sequence")?;
    let sequence = as_u64(last, "sequence")?
        .checked_add(1)
        .ok_or_else(|| Error::generic("recovery evidence sequence overflow"))?;
    let now = db_now_conn(tx.as_mut()).await?;
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "INSERT INTO session_recovery_evidence (org_id, session_id, evidence_record_id, \
             record_sequence, evidence_class, execution_epoch, source, evidence_json, recorded_at) \
             VALUES ({org_bind}, ?, ?, ?, ?, ?, ?, ?, ?)"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(&record.session_id)
        .bind(&record.evidence_record_id)
        .bind(as_i64(sequence, "sequence")?)
        .bind(record.evidence.class().as_str())
        .bind(as_i64(record.execution_epoch, "execution_epoch")?)
        .bind(&record.source)
        .bind(serde_json::to_string(&record.evidence)?)
        .bind(&now)
        .execute(&mut **tx)
        .await?;
    get_recovery_evidence_in_tx(tx, org_id, &record.session_id, &record.evidence_record_id)
        .await?
        .ok_or_else(|| Error::generic("recovery evidence vanished after insert"))
}

async fn get_recovery_evidence_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    evidence_record_id: &str,
) -> Result<Option<StoredRecoveryEvidence>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {RECOVERY_EVIDENCE_SELECT} FROM session_recovery_evidence \
             WHERE org_id = {org_bind} AND session_id = ? AND evidence_record_id = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .bind(evidence_record_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|row| row_to_recovery_evidence(&row))
        .transpose()
}

pub(super) async fn list_recovery_evidence_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
) -> Result<Vec<StoredRecoveryEvidence>> {
    let org_bind = uuid_bind(tx.as_mut());
    let sql = portable_conn(
        tx.as_mut(),
        &format!(
            "SELECT {RECOVERY_EVIDENCE_SELECT} FROM session_recovery_evidence \
             WHERE org_id = {org_bind} AND session_id = ? ORDER BY record_sequence"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(session_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(row_to_recovery_evidence)
        .collect()
}

/// The newest record of `session_id` that holds exactly `evidence`: the
/// record a persisted recovery instruction refers to.
pub(super) async fn latest_matching_evidence_in_tx(
    tx: &mut Transaction<'_, Any>,
    org_id: &str,
    session_id: &str,
    evidence: &RecoveryEvidence,
) -> Result<Option<StoredRecoveryEvidence>> {
    Ok(list_recovery_evidence_in_tx(tx, org_id, session_id)
        .await?
        .into_iter()
        .rev()
        .find(|stored| stored.evidence == *evidence))
}

fn row_to_recovery_evidence(row: &sqlx::any::AnyRow) -> Result<StoredRecoveryEvidence> {
    // The evidence is validated again when it is read (`RecoveryEvidence`'s
    // deserializer), and its class must be the class the row was filed under.
    let evidence: RecoveryEvidence = serde_json::from_str(row.try_get("evidence_json")?)?;
    let class_name: String = row.try_get("evidence_class")?;
    if evidence.class().as_str() != class_name {
        return Err(Error::generic(format!(
            "recovery evidence filed as '{class_name}' holds a '{}' record",
            evidence.class().as_str()
        )));
    }
    Ok(StoredRecoveryEvidence {
        evidence_record_id: row.try_get("evidence_record_id")?,
        session_id: row.try_get("session_id")?,
        sequence: as_u64(row.try_get("record_sequence")?, "record_sequence")?,
        class: evidence.class(),
        execution_epoch: as_u64(row.try_get("execution_epoch")?, "execution_epoch")?,
        source: row.try_get("source")?,
        evidence,
        recorded_at: row.try_get("recorded_at")?,
    })
}
