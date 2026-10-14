// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable operations — the pure half of `Graph-Workflows.md` §"Shared
//! operation API" (milestone GW1).
//!
//! An operation is a unit of work a program or a graph asks the server to run
//! **exactly once per stable key**. The wire contract lives in
//! [`ah_rest_api_contract::workflow`]; persistence, locking and dispatch live in
//! `handlers::operations`. This module holds the rules that have to be right
//! and that are testable without a server:
//!
//! - how a create request is normalized and fingerprinted, so a replay with the
//!   same key and the same input is recognised and a different input under the
//!   same key is a conflict ([`normalize_request`]);
//! - how a session's observed outcome settles an operation, including the
//!   output-schema check at the operation boundary ([`settle_from_session`]);
//! - which lifecycle transitions are legal ([`cancel_allowed`],
//!   [`resume_allowed`]);
//! - the durable document's event log and receipts.
//!
//! ## The crash window, and why it is closed by labels
//!
//! Dispatch is two durable writes with an effect between them: claim the
//! attempt, create the session, record the session. A server that stops after
//! the session exists but before it is recorded leaves the operation `pending`
//! with a claim and no session. The created session carries
//! [`OPERATION_LABEL`] and [`OPERATION_ATTEMPT_LABEL`], both server-owned, so
//! the next touch of the operation finds it ([`find_recovered_session`]) and
//! adopts it instead of creating a duplicate. Only if no such session exists,
//! and the claim's lease has lapsed ([`claim_is_live`]), is the claimed attempt
//! dispatched again: a live claim belongs to a replica that may be creating the
//! session right now.
//!
//! A replica whose claim lapsed while it was still alive and creating the
//! session leaves a second labelled session once another replica has taken
//! the attempt over (or a cancel settled the operation). Only the bound
//! session executes the operation; any other labelled session is an orphan
//! ([`is_orphan`]) and is stopped. [`DispatchPoint`] names the two in-doubt
//! points, and [`OperationDispatchProbe`] (test-support only) lets the tests
//! of these races hold a dispatch at one.
//!
//! ## Storage
//!
//! [`StoredOperation`] is one row of `task_operations`
//! ([`ah_local_db::TaskOperationStore`]): the record and event log travel as
//! the row's JSON document, the dispatch claim, the bound session (held
//! unique by the database) and the compare-and-swap revision as its own
//! columns ([`StoredOperation::to_row`],
//! [`StoredOperation::from_row`]).

use std::collections::HashMap;

use ah_local_db::{DispatchClaim, TaskOperationRow};
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::workflow::{
    ContractError, ContractErrorCode, ContractViolation, CreateOperationRequest, OperationEvent,
    OperationEventKind, OperationReceipt, OperationReceiptKind, OperationRecord, OperationStatus,
    content_digest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The label naming the operation a session executes. Server-owned
/// (`output_schema::is_server_owned_label`): a spawner that could write it
/// could plant a session for a recovering operation to adopt.
pub const OPERATION_LABEL: &str = "sdk.operation";
/// The label carrying the operation's caller-chosen key, for humans reading a
/// session list.
pub const OPERATION_KEY_LABEL: &str = "sdk.operationKey";
/// The dispatch attempt that created the session.
pub const OPERATION_ATTEMPT_LABEL: &str = "sdk.operationAttempt";

/// The most operations one task may hold. Reported by `GET /sdk` as
/// `limits.operations` so a program can see it before it hits it.
pub const MAX_OPERATIONS_PER_TASK: usize = 4096;
/// The largest normalized request accepted, in bytes of canonical JSON.
pub const MAX_OPERATION_REQUEST_BYTES: usize = 256 * 1024;
/// The most events one operation keeps. The log is bounded because a
/// misbehaving client can drive lifecycle calls in a loop; the record itself
/// (status, receipts, error) is never truncated.
pub const MAX_OPERATION_EVENTS: usize = 256;
/// The longest a single `wait` call holds the request open.
pub const MAX_WAIT_MILLIS: u64 = 60_000;
/// The default `wait` when the caller names none.
pub const DEFAULT_WAIT_MILLIS: u64 = 30_000;

/// One stored operation: the row's JSON document plus the two columns that
/// are not part of it.
///
/// `dispatch_claim` is deliberately NOT part of the wire record: it is the
/// server's own note that an effect may be in flight, and its only reader is
/// dispatch and recovery. It lives in the row's claim columns, so it is
/// skipped when the document is serialized.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredOperation {
    pub store_version: u32,
    pub record: OperationRecord,
    #[serde(default)]
    pub events: Vec<OperationEvent>,
    /// The attempt claimed before its session was created and not yet
    /// recorded. `Some` with no `record.session_id` is the crash window.
    #[serde(skip)]
    pub dispatch_claim: Option<DispatchClaim>,
    /// The next event sequence number. Kept separately from `events.len()`
    /// because the log is bounded and sequence numbers must never repeat.
    #[serde(default)]
    pub next_event_seq: u64,
    /// The revision this copy was read at (or last written at): the
    /// compare-and-swap token of its next write. `None` for an operation not
    /// yet recorded.
    #[serde(skip)]
    pub stored_revision: Option<u64>,
}

/// The current store document version.
pub const STORE_VERSION: u32 = 1;

impl StoredOperation {
    /// Append an event, keeping the log bounded, and bump the revision.
    pub fn push_event(
        &mut self,
        kind: OperationEventKind,
        now: &str,
        attempt: Option<u32>,
        session_id: Option<String>,
        detail: Option<String>,
    ) {
        let seq = self.next_event_seq;
        self.next_event_seq += 1;
        self.events.push(OperationEvent {
            seq,
            at: now.to_string(),
            kind,
            attempt,
            session_id,
            detail,
        });
        if self.events.len() > MAX_OPERATION_EVENTS {
            let excess = self.events.len() - MAX_OPERATION_EVENTS;
            self.events.drain(..excess);
        }
        self.touch(now);
    }

    /// Record a durable change.
    pub fn touch(&mut self, now: &str) {
        self.record.revision += 1;
        self.record.updated_at = now.to_string();
    }

    /// Append a receipt. Receipts are append-only evidence; nothing removes one.
    pub fn push_receipt(
        &mut self,
        kind: OperationReceiptKind,
        reference: &str,
        attempt: u32,
        now: &str,
    ) {
        self.record.receipts.push(OperationReceipt {
            kind,
            reference: reference.to_string(),
            attempt,
            recorded_at: now.to_string(),
        });
    }

    /// Settle into `status` with `error`, clearing any result.
    pub fn settle(&mut self, status: OperationStatus, error: Option<ContractError>, now: &str) {
        self.record.status = status;
        self.record.error = error;
        if status != OperationStatus::Succeeded {
            // ABSENT, not null: a status other than `succeeded` supplies no
            // successful result, and a stale one must not survive a transition.
            self.record.result = None;
        }
        self.record.settled_at = status.is_settled().then(|| now.to_string());
        self.touch(now);
    }

    /// The `task_operations` row for this operation.
    pub fn to_row(&self) -> Result<TaskOperationRow, String> {
        let document = serde_json::to_string(self)
            .map_err(|err| format!("serialize operation {}: {err}", self.record.id))?;
        let revision = i64::try_from(self.record.revision)
            .map_err(|_| format!("operation {} revision is out of range", self.record.id))?;
        Ok(TaskOperationRow {
            task_id: self.record.task_id.clone(),
            operation_id: self.record.id.clone(),
            run_id: self.record.scope.run_id.clone(),
            definition_revision: self.record.scope.definition_revision.clone(),
            key: self.record.key.clone(),
            status: self.record.status.to_string(),
            revision,
            claim: self.dispatch_claim.clone(),
            session_id: self.record.session_id.clone(),
            document,
            created_at: self.record.created_at.clone(),
            updated_at: self.record.updated_at.clone(),
        })
    }

    /// Read a `task_operations` row back.
    ///
    /// The columns duplicated out of the document must agree with it: a row
    /// whose revision, status or identity disagrees with its own document was
    /// not written by [`Self::to_row`], and acting on it could dispatch work
    /// twice or settle the wrong operation.
    pub fn from_row(row: TaskOperationRow) -> Result<Self, String> {
        let mut stored: StoredOperation = serde_json::from_str(&row.document)
            .map_err(|err| format!("stored operation {} is unreadable: {err}", row.operation_id))?;
        if stored.store_version != STORE_VERSION {
            return Err(format!(
                "stored operation {} has store version {}, which this build cannot read",
                row.operation_id, stored.store_version
            ));
        }
        let consistent = stored.record.id == row.operation_id
            && stored.record.task_id == row.task_id
            && stored.record.key == row.key
            && i64::try_from(stored.record.revision).ok() == Some(row.revision)
            && stored.record.status.to_string() == row.status
            // The binding column is written from the document, so it must
            // agree: a session the column holds unique but the record does not
            // name (or the reverse) would let two operations share one.
            && row.session_id == stored.record.session_id;
        if !consistent {
            return Err(format!(
                "stored operation {} disagrees with its own row (revision {}, status {})",
                row.operation_id, row.revision, row.status
            ));
        }
        stored.dispatch_claim = row.claim;
        stored.stored_revision = Some(stored.record.revision);
        Ok(stored)
    }

    /// The `ETag` for lifecycle mutations: the operation's id and revision.
    ///
    /// Derived from the revision rather than the bytes so it changes exactly
    /// when the operation does, and so two reads of an unchanged operation agree
    /// even if serialization details differ between builds.
    pub fn etag(&self) -> String {
        format!("\"{}-r{}\"", self.record.id, self.record.revision)
    }
}

/// A create request reduced to what identifies it, with its fingerprint.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedRequest {
    /// The request as stored on the record (`OperationRecord::request`).
    pub value: Value,
    /// `sha256:` digest of the identity-bearing fields.
    pub digest: String,
}

/// Normalize a request and fingerprint the part that identifies it.
///
/// `contractVersion` is excluded from the digest: it says how the request was
/// SPELLED, not what it asks for, so a client that upgrades its contract
/// version and retries the same key still names the same operation. Every
/// other field — kind, input, schemas, prompt, requirements, tier — is
/// identity: changing any of them under the same key is a conflict.
///
/// Normalization goes through the typed request, so equivalent spellings (the
/// short `{feature}` and long `{name, versionReq}` requirement forms, absent
/// versus default fields) fingerprint the same.
pub fn normalize_request(
    request: &CreateOperationRequest,
) -> Result<NormalizedRequest, ContractError> {
    let value = serde_json::to_value(request).map_err(|err| {
        ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!("operation request cannot be serialized: {err}"),
        )
    })?;
    let mut identity = value.clone();
    if let Some(object) = identity.as_object_mut() {
        object.remove("contractVersion");
    }
    let canonical = ah_rest_api_contract::workflow::canonical_json(&value);
    if canonical.len() > MAX_OPERATION_REQUEST_BYTES {
        return Err(ContractError::new(
            ContractErrorCode::InvalidOperation,
            format!(
                "operation request is {} bytes; the limit is {MAX_OPERATION_REQUEST_BYTES}",
                canonical.len()
            ),
        ));
    }
    Ok(NormalizedRequest {
        value,
        digest: content_digest(&identity),
    })
}

/// What the server observed about the session an operation is bound to.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedExecution {
    pub status: SessionStatus,
    /// The session's recorded `sdk.result`, if any.
    pub result: Option<Value>,
    /// The session's `sdk.failureReason`, if any.
    pub failure_reason: Option<String>,
}

/// Fold a bound session's outcome into a `running` operation.
///
/// Returns whether anything changed. Only a `running` operation is settled
/// here; an operation in any other status is not bound to a live execution.
///
/// The output schema is checked AGAIN at the operation boundary even though
/// `submitResult` validated it: a session can complete without submitting, and
/// "completed with nothing" must surface as `output_missing` — a failure that
/// supplies no result — never as a success with an absent value.
pub fn settle_from_session(
    stored: &mut StoredOperation,
    output_schema: Option<&Value>,
    observed: &ObservedExecution,
    now: &str,
) -> bool {
    if stored.record.status != OperationStatus::Running {
        return false;
    }
    let session_id = stored.record.session_id.clone();
    match &observed.status {
        SessionStatus::Completed => match (output_schema, observed.result.as_ref()) {
            (Some(schema), Some(result)) => match crate::output_schema::validate(schema, result) {
                Ok(()) => succeed(stored, Some(result.clone()), now),
                Err(violations) => {
                    let error = ContractError::new(
                        ContractErrorCode::OutputSchemaViolation,
                        "the execution's result does not satisfy the operation's outputSchema",
                    )
                    .with_violations(contract_violations(violations));
                    fail(stored, error, now);
                }
            },
            (Some(_), None) => {
                let error = ContractError::new(
                    ContractErrorCode::OutputMissing,
                    format!(
                        "session {} completed without submitting the result its outputSchema \
                         requires",
                        session_id.as_deref().unwrap_or("?")
                    ),
                );
                fail(stored, error, now);
            }
            (None, result) => succeed(stored, result.cloned(), now),
        },
        SessionStatus::Cancelled | SessionStatus::Stopped => {
            let error = ContractError::new(
                ContractErrorCode::Cancelled,
                format!(
                    "session {} ended {}",
                    session_id.as_deref().unwrap_or("?"),
                    observed.status
                ),
            );
            stored.settle(OperationStatus::Cancelled, Some(error), now);
            stored.push_event(OperationEventKind::Cancelled, now, None, session_id, None);
        }
        status if status.is_terminal() => {
            let reason = observed
                .failure_reason
                .as_deref()
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!(
                    "session {} ended {status}{reason} without succeeding",
                    session_id.as_deref().unwrap_or("?")
                ),
            );
            fail(stored, error, now);
        }
        _ => return false,
    }
    true
}

fn succeed(stored: &mut StoredOperation, result: Option<Value>, now: &str) {
    stored.settle(OperationStatus::Succeeded, None, now);
    stored.record.result = result;
    let session_id = stored.record.session_id.clone();
    stored.push_event(OperationEventKind::Succeeded, now, None, session_id, None);
}

fn fail(stored: &mut StoredOperation, error: ContractError, now: &str) {
    let detail = error.to_string();
    stored.settle(OperationStatus::Failed, Some(error), now);
    let session_id = stored.record.session_id.clone();
    stored.push_event(
        OperationEventKind::Failed,
        now,
        None,
        session_id,
        Some(detail),
    );
}

/// Translate the server's schema violations into the contract's shape.
pub fn contract_violations(
    violations: Vec<crate::output_schema::SchemaViolation>,
) -> Vec<ContractViolation> {
    violations
        .into_iter()
        .map(|violation| ContractViolation {
            path: violation.path,
            message: violation.message,
        })
        .collect()
}

/// Find the session a claimed-but-unrecorded dispatch created.
///
/// Both labels must match: a session from an EARLIER attempt of the same
/// operation is evidence about that attempt, not this one. Sorted so that, if
/// two exist (only possible with two servers racing one claim), the choice is
/// deterministic and the duplicate is visible rather than silently orphaned
/// at random.
pub fn find_recovered_session<'a>(
    labels_by_session: impl IntoIterator<Item = (&'a str, &'a HashMap<String, String>)>,
    operation_id: &str,
    attempt: u32,
) -> Option<String> {
    let attempt = attempt.to_string();
    let mut found: Vec<&str> = labels_by_session
        .into_iter()
        .filter(|(_, labels)| {
            labels.get(OPERATION_LABEL).map(String::as_str) == Some(operation_id)
                && labels.get(OPERATION_ATTEMPT_LABEL) == Some(&attempt)
        })
        .map(|(session_id, _)| session_id)
        .collect();
    found.sort_unstable();
    found.first().map(|session_id| (*session_id).to_string())
}

/// Whether a dispatch claim is still honoured at `now`.
///
/// A deadline that does not parse is an error rather than "expired": treating
/// it as lapsed would let a second replica start an attempt the first may be
/// starting.
pub fn claim_is_live(
    claim: &DispatchClaim,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<bool, String> {
    let deadline = chrono::DateTime::parse_from_rfc3339(&claim.deadline).map_err(|err| {
        format!(
            "dispatch claim deadline '{}' is not RFC 3339: {err}",
            claim.deadline
        )
    })?;
    Ok(deadline.with_timezone(&chrono::Utc) > now)
}

/// The claim a replica records before it creates the session of `attempt`.
pub fn new_claim(
    attempt: u32,
    owner: &str,
    now: chrono::DateTime<chrono::Utc>,
    lease: std::time::Duration,
) -> DispatchClaim {
    let lease = chrono::Duration::from_std(lease).unwrap_or_else(|_| chrono::Duration::days(1));
    DispatchClaim {
        attempt,
        owner: owner.to_string(),
        deadline: (now + lease).to_rfc3339(),
    }
}

/// Whether `cancel` may act on an operation in `status`.
///
/// Anything not yet terminal can be cancelled. A terminal operation cannot be
/// "cancelled" after the fact — that would rewrite a success or a failure.
pub fn cancel_allowed(status: OperationStatus) -> bool {
    !status.is_terminal()
}

/// Whether `resume` may act on an operation in `status`.
///
/// Only the two settled-but-unfinished states: work refused for placement or
/// for budget that may now fit. A failed operation is NOT resumable: outward
/// work defaults to no automatic retry, and re-running it is a new key's
/// decision, made with context the server does not have.
pub fn resume_allowed(status: OperationStatus) -> bool {
    matches!(status, OperationStatus::Blocked | OperationStatus::Deferred)
}

/// Compare an `If-Match` header with the operation's current ETag.
///
/// `*` matches any existing operation, as it does for the graph and loop state.
pub fn if_match_satisfied(if_match: &str, current: &str) -> bool {
    let if_match = if_match.trim();
    if_match == "*" || if_match.split(',').any(|candidate| candidate.trim() == current)
}

/// Whether a live session carrying `stored`'s [`OPERATION_LABEL`] is an
/// ORPHAN: a session started for the operation that is not, and can no longer
/// become, its execution.
///
/// Only the bound session executes an operation. A labelled session is the
/// loser of a dispatch race — its replica's claim lapsed while it was creating
/// the session and another replica finished the attempt, or a cancel settled
/// the operation first — once the operation has moved past `pending`. While
/// the operation is still `pending` the labelled session may be exactly the
/// one recovery is about to bind ([`find_recovered_session`]), so it is never
/// an orphan then.
///
/// The caller has established that the session carries this operation's
/// label; the label is server-owned, so such a session was started for this
/// operation and for nothing else.
pub fn is_orphan(stored: &StoredOperation, session_id: &str) -> bool {
    stored.record.status != OperationStatus::Pending
        && stored.record.session_id.as_deref() != Some(session_id)
}

/// The two points of a dispatch where a server that stops leaves the
/// operation in doubt (see the module docs on the crash window).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DispatchPoint {
    /// The attempt's claim is durable; its session does not exist yet.
    Claimed,
    /// The session exists; the operation has not recorded it.
    SessionCreated,
}

/// What a [`OperationDispatchProbe`] tells the dispatch to do next.
#[cfg(feature = "test-support")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchProbeAction {
    /// Carry on as if nothing had happened.
    Continue,
    /// Behave as a server that stopped at this point: write nothing more for
    /// this dispatch and fail the request.
    Abandon,
}

/// Test-support seam into the dispatch's in-doubt windows.
///
/// The races the operation API must survive — a replica whose claim lapses
/// while it is still alive and creating the session, a cancel arriving
/// between the claim and the session, a replica that stalls past its lease
/// and then stops after creating its session — happen between two awaits of
/// one request. A sleep cannot place another replica's action inside that
/// window deterministically; a probe that the dispatch awaits at the window
/// can. It is `None` in every server that is not a test of these races, and
/// it is compiled only with the `test-support` feature.
#[cfg(feature = "test-support")]
#[async_trait::async_trait]
pub trait OperationDispatchProbe: Send + Sync + std::fmt::Debug {
    /// Called when a dispatch of `attempt` of `operation_id` reaches `point`.
    async fn reached(
        &self,
        point: DispatchPoint,
        operation_id: &str,
        attempt: u32,
    ) -> DispatchProbeAction;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::workflow::{
        OperationCaller, OperationKind, OperationScope, SessionOperationRequest,
    };
    use serde_json::json;

    fn session_request(prompt: &str) -> CreateOperationRequest {
        CreateOperationRequest::Session(SessionOperationRequest {
            contract_version: 1,
            key: "k".into(),
            scope: OperationScope::default(),
            input: Some(json!({"b": 1, "a": 2})),
            input_schema: None,
            output_schema: None,
            output_repair_attempts: None,
            role: Some("reviewer".into()),
            prompt: Some(prompt.into()),
            requires: Vec::new(),
            tier: None,
            timeout_minutes: None,
            parent_session_ids: Vec::new(),
            adopt_session_id: None,
        })
    }

    fn stored(status: OperationStatus) -> StoredOperation {
        StoredOperation {
            store_version: STORE_VERSION,
            record: OperationRecord {
                contract_version: 1,
                id: "op_0123456789abcdef0123456789abcdef".into(),
                task_id: "t".into(),
                key: "k".into(),
                scope: OperationScope::default(),
                kind: OperationKind::Session,
                status,
                input_digest: "sha256:x".into(),
                request: json!({}),
                revision: 1,
                attempts: 1,
                session_id: Some("s-1".into()),
                execution_contract: None,
                result: None,
                error: None,
                receipts: Vec::new(),
                created_by: OperationCaller {
                    role: "manager".into(),
                    subject: "manager:t".into(),
                },
                created_at: "t0".into(),
                updated_at: "t0".into(),
                settled_at: None,
            },
            events: Vec::new(),
            dispatch_claim: None,
            next_event_seq: 0,
            stored_revision: None,
        }
    }

    fn observed(status: SessionStatus, result: Option<Value>) -> ObservedExecution {
        ObservedExecution {
            status,
            result,
            failure_reason: None,
        }
    }

    #[test]
    fn digest_ignores_contract_version_and_key_order_but_not_input() {
        let a = normalize_request(&session_request("p")).unwrap();
        let mut bumped = session_request("p");
        let CreateOperationRequest::Session(inner) = &mut bumped;
        inner.contract_version = 2;
        assert_eq!(normalize_request(&bumped).unwrap().digest, a.digest);
        assert_ne!(
            normalize_request(&session_request("q")).unwrap().digest,
            a.digest
        );
        assert_eq!(a.value["kind"], "session");
    }

    #[test]
    fn oversized_requests_are_refused() {
        let huge = "x".repeat(MAX_OPERATION_REQUEST_BYTES + 1);
        let err = normalize_request(&session_request(&huge)).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::InvalidOperation);
    }

    #[test]
    fn completed_with_a_valid_result_succeeds() {
        let mut op = stored(OperationStatus::Running);
        let schema = json!({"type": "object", "required": ["ok"]});
        assert!(settle_from_session(
            &mut op,
            Some(&schema),
            &observed(SessionStatus::Completed, Some(json!({"ok": true}))),
            "t1"
        ));
        assert_eq!(op.record.status, OperationStatus::Succeeded);
        assert_eq!(op.record.result, Some(json!({"ok": true})));
        assert!(op.record.settled_at.is_some());
        assert_eq!(
            op.events.last().unwrap().kind,
            OperationEventKind::Succeeded
        );
    }

    #[test]
    fn completed_without_the_declared_result_fails_with_no_result() {
        let mut op = stored(OperationStatus::Running);
        let schema = json!({"type": "object"});
        settle_from_session(
            &mut op,
            Some(&schema),
            &observed(SessionStatus::Completed, None),
            "t1",
        );
        assert_eq!(op.record.status, OperationStatus::Failed);
        assert_eq!(
            op.record.error.as_ref().unwrap().error,
            ContractErrorCode::OutputMissing
        );
        assert!(op.record.result.is_none());
    }

    #[test]
    fn completed_with_an_invalid_result_is_an_output_schema_violation() {
        let mut op = stored(OperationStatus::Running);
        let schema = json!({"type": "object", "required": ["ok"]});
        settle_from_session(
            &mut op,
            Some(&schema),
            &observed(SessionStatus::Completed, Some(json!({"nope": 1}))),
            "t1",
        );
        assert_eq!(op.record.status, OperationStatus::Failed);
        let error = op.record.error.as_ref().unwrap();
        assert_eq!(error.error, ContractErrorCode::OutputSchemaViolation);
        assert!(!error.context.violations.is_empty());
        assert!(op.record.result.is_none());
    }

    #[test]
    fn completed_without_a_schema_succeeds_with_whatever_was_recorded() {
        let mut op = stored(OperationStatus::Running);
        settle_from_session(
            &mut op,
            None,
            &observed(SessionStatus::Completed, None),
            "t1",
        );
        assert_eq!(op.record.status, OperationStatus::Succeeded);
        assert!(op.record.result.is_none());
    }

    #[test]
    fn failed_cancelled_and_resource_terminal_sessions_supply_no_result() {
        for (status, expected, code) in [
            (
                SessionStatus::Failed,
                OperationStatus::Failed,
                ContractErrorCode::ExecutionFailed,
            ),
            (
                SessionStatus::Finished,
                OperationStatus::Failed,
                ContractErrorCode::ExecutionFailed,
            ),
            (
                SessionStatus::Reclaimed,
                OperationStatus::Failed,
                ContractErrorCode::ExecutionFailed,
            ),
            (
                SessionStatus::Cancelled,
                OperationStatus::Cancelled,
                ContractErrorCode::Cancelled,
            ),
            (
                SessionStatus::Stopped,
                OperationStatus::Cancelled,
                ContractErrorCode::Cancelled,
            ),
        ] {
            let mut op = stored(OperationStatus::Running);
            settle_from_session(
                &mut op,
                None,
                &observed(status.clone(), Some(json!(1))),
                "t1",
            );
            assert_eq!(op.record.status, expected, "{status}");
            assert_eq!(op.record.error.as_ref().unwrap().error, code, "{status}");
            assert!(op.record.result.is_none(), "{status}");
        }
    }

    #[test]
    fn a_failure_reason_reaches_the_error_detail() {
        let mut op = stored(OperationStatus::Running);
        let observed = ObservedExecution {
            status: SessionStatus::Failed,
            result: None,
            failure_reason: Some("output_schema_unsatisfied".into()),
        };
        settle_from_session(&mut op, None, &observed, "t1");
        assert!(op.record.error.unwrap().detail.contains("output_schema_unsatisfied"));
    }

    #[test]
    fn live_sessions_and_non_running_operations_do_not_settle() {
        let mut op = stored(OperationStatus::Running);
        assert!(!settle_from_session(
            &mut op,
            None,
            &observed(SessionStatus::Running, None),
            "t1"
        ));
        assert_eq!(op.record.status, OperationStatus::Running);
        let mut blocked = stored(OperationStatus::Blocked);
        assert!(!settle_from_session(
            &mut blocked,
            None,
            &observed(SessionStatus::Completed, None),
            "t1"
        ));
    }

    #[test]
    fn recovery_requires_both_operation_and_attempt_labels() {
        let op = "op_0123456789abcdef0123456789abcdef";
        let mine = HashMap::from([
            (OPERATION_LABEL.to_string(), op.to_string()),
            (OPERATION_ATTEMPT_LABEL.to_string(), "2".to_string()),
        ]);
        let earlier = HashMap::from([
            (OPERATION_LABEL.to_string(), op.to_string()),
            (OPERATION_ATTEMPT_LABEL.to_string(), "1".to_string()),
        ]);
        let other = HashMap::from([
            (
                OPERATION_LABEL.to_string(),
                "op_ffffffffffffffffffffffffffffffff".to_string(),
            ),
            (OPERATION_ATTEMPT_LABEL.to_string(), "2".to_string()),
        ]);
        let sessions = [
            ("s-earlier", &earlier),
            ("s-other", &other),
            ("s-mine", &mine),
        ];
        assert_eq!(
            find_recovered_session(sessions, op, 2).as_deref(),
            Some("s-mine")
        );
        assert_eq!(find_recovered_session(sessions, op, 3), None);
    }

    #[test]
    fn lifecycle_transitions() {
        use OperationStatus::*;
        for status in [Pending, Running, Blocked, Deferred] {
            assert!(cancel_allowed(status));
        }
        for status in [Succeeded, Failed, Cancelled] {
            assert!(!cancel_allowed(status));
            assert!(!resume_allowed(status));
        }
        assert!(resume_allowed(Blocked) && resume_allowed(Deferred));
        assert!(!resume_allowed(Pending) && !resume_allowed(Running));
    }

    #[test]
    fn only_the_bound_session_executes_an_operation_past_pending() {
        use OperationStatus::*;
        // `stored` binds `s-1`.
        for status in [Running, Succeeded, Failed, Cancelled, Blocked, Deferred] {
            let op = stored(status);
            assert!(!is_orphan(&op, "s-1"), "{status}: the bound session");
            assert!(is_orphan(&op, "s-2"), "{status}: a labelled loser");
        }
        // A settled operation with no execution at all: every labelled
        // session is a loser.
        let mut cancelled = stored(Cancelled);
        cancelled.record.session_id = None;
        assert!(is_orphan(&cancelled, "s-1"));
        // Pending: the labelled session may be the one recovery binds next.
        let mut pending = stored(Pending);
        pending.record.session_id = None;
        assert!(!is_orphan(&pending, "s-2"));
    }

    #[test]
    fn event_log_is_bounded_and_sequence_numbers_never_repeat() {
        let mut op = stored(OperationStatus::Pending);
        for _ in 0..(MAX_OPERATION_EVENTS + 10) {
            op.push_event(OperationEventKind::Resumed, "t", None, None, None);
        }
        assert_eq!(op.events.len(), MAX_OPERATION_EVENTS);
        assert_eq!(op.events.first().unwrap().seq, 10);
        assert_eq!(
            op.events.last().unwrap().seq,
            (MAX_OPERATION_EVENTS + 9) as u64
        );
        assert_eq!(op.record.revision, 1 + (MAX_OPERATION_EVENTS + 10) as u64);
    }

    #[test]
    fn rows_round_trip_with_the_claim_in_its_columns() {
        let mut op = stored(OperationStatus::Pending);
        op.push_event(OperationEventKind::IntentRecorded, "t0", None, None, None);
        op.dispatch_claim = Some(DispatchClaim {
            attempt: 2,
            owner: "replica-a".into(),
            deadline: "2026-10-09T00:02:00+00:00".into(),
        });
        let row = op.to_row().unwrap();
        assert_eq!(row.revision, 2);
        assert_eq!(row.status, "pending");
        assert_eq!(row.claim, op.dispatch_claim);
        assert!(
            !row.document.contains("replica-a"),
            "the claim lives in its columns, not the document"
        );
        let back = StoredOperation::from_row(row).unwrap();
        assert_eq!(back.stored_revision, Some(2));
        assert_eq!(back.record, op.record);
        assert_eq!(back.events, op.events);
        assert_eq!(back.dispatch_claim, op.dispatch_claim);
    }

    #[test]
    fn a_row_that_disagrees_with_its_document_is_refused() {
        let op = stored(OperationStatus::Running);
        let mut row = op.to_row().unwrap();
        row.revision += 1;
        assert!(StoredOperation::from_row(row).is_err());
        let mut row = op.to_row().unwrap();
        row.status = "succeeded".into();
        assert!(StoredOperation::from_row(row).is_err());
        let mut row = op.to_row().unwrap();
        row.document = row.document.replace("\"storeVersion\":1", "\"storeVersion\":9");
        assert!(StoredOperation::from_row(row).is_err());
        // A binding column naming a session the document does not.
        let mut row = op.to_row().unwrap();
        row.session_id = Some("someone-else".into());
        assert!(StoredOperation::from_row(row).is_err());
        // ... and a record naming a session the binding column does not hold.
        let mut row = op.to_row().unwrap();
        row.session_id = None;
        assert!(StoredOperation::from_row(row).is_err());
    }

    #[test]
    fn claims_lapse_at_their_deadline_and_unparsable_deadlines_are_errors() {
        let now = chrono::Utc::now();
        let claim = new_claim(1, "replica-a", now, std::time::Duration::from_secs(5));
        assert!(claim_is_live(&claim, now).unwrap());
        assert!(!claim_is_live(&claim, now + chrono::Duration::seconds(6)).unwrap());
        let broken = DispatchClaim {
            attempt: 1,
            owner: "replica-a".into(),
            deadline: "soon".into(),
        };
        assert!(claim_is_live(&broken, now).is_err());
    }

    #[test]
    fn etags_follow_the_revision_and_if_match_accepts_star_and_lists() {
        let mut op = stored(OperationStatus::Pending);
        let before = op.etag();
        op.touch("t1");
        assert_ne!(op.etag(), before);
        assert!(if_match_satisfied("*", &op.etag()));
        assert!(if_match_satisfied(
            &format!("\"x\", {}", op.etag()),
            &op.etag()
        ));
        assert!(!if_match_satisfied(&before, &op.etag()));
    }
}
