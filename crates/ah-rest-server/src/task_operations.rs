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

use ah_local_db::{DispatchClaim, TaskOperationRow, WaitRegistration, wait_event_timestamp};
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::workflow::{
    ContractError, ContractErrorCode, ContractViolation, CreateOperationRequest, OperationEvent,
    OperationEventKind, OperationKind, OperationReceipt, OperationReceiptKind, OperationRecord,
    OperationStatus, WaitUntil, content_digest,
};
use ah_rest_api_contract::workflow_run::RunLineageEntry;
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
/// The server-owned label marking a session as an operation's EXECUTION
/// session — one that runs a pinned script or a registered workflow command
/// instead of an agent. Its value is the operation kind. The executor runs
/// such a session's program from the operation's durable record; a spawner
/// that could write the label could make an executor run a planted program,
/// so only the operation dispatcher sets it
/// (`output_schema::is_server_owned_label`).
pub const EXECUTION_LABEL: &str = "sdk.execution";
/// How many times an execution or an effect is attempted automatically when
/// repeating it is known to be safe (nothing ran, it is declared idempotent,
/// or the receiver honours its idempotency key). Past it the operation fails
/// rather than loop on an executor or receiver that keeps failing mid-way.
pub const MAX_AUTOMATIC_ATTEMPTS: u32 = 3;
/// The largest result an execution may write, in bytes.
pub const MAX_EXECUTION_RESULT_BYTES: usize = 256 * 1024;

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
    /// How the bound execution session's run ended, as its executor reported
    /// it (`script`/`workflow` operations). Server state, never on the wire
    /// record: the record shows the settlement it led to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_report: Option<ExecutionReport>,
    /// A random value the dispatch of an in-process effect (a human-response
    /// wait's feedback request) stamps on the effect before performing it, so
    /// a replica that takes the dispatch over finds the effect it may have
    /// produced instead of producing a second one. Recorded with the claim,
    /// before the effect, and never shown on the wire record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_nonce: Option<String>,
    /// The nested-workflow path this operation's execution acts within,
    /// outermost first (Graph-Workflows GW4, `specs/Graph-Workflows.md`
    /// §"Workflow runs"): a run that execution starts — with the SDK token
    /// bound to this operation — is nested under it, one level below its
    /// last entry. Recorded by the server when the operation is created and
    /// never changed:
    ///
    /// - for a run's node, the run's own path plus that node (the run
    ///   creates it; no SDK caller can create an operation scoped to a
    ///   workflow run);
    /// - for an operation an execution's token creates, that execution's own
    ///   path — what an execution starts stays inside its path, however many
    ///   operations it goes through;
    /// - empty for one a caller holding no execution's token creates.
    ///
    /// Server state, never on the wire record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nesting: Vec<RunLineageEntry>,
}

/// The current store document version.
pub const STORE_VERSION: u32 = 1;

impl StoredOperation {
    /// The request this operation was created from, typed.
    pub fn request(&self) -> Result<CreateOperationRequest, String> {
        serde_json::from_value(self.record.request.clone())
            .map_err(|err| format!("stored operation {} request: {err}", self.record.id))
    }

    /// The receipt of `kind` recorded for `attempt`, latest first.
    pub fn receipt(&self, kind: OperationReceiptKind, attempt: u32) -> Option<&OperationReceipt> {
        self.record
            .receipts
            .iter()
            .rev()
            .find(|receipt| receipt.kind == kind && receipt.attempt == attempt)
    }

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
            wait: self.wait_registration()?,
        })
    }

    /// The registration an event `wait` records with its insert
    /// ([`ah_local_db::WaitRegistration`]): the event it matches, when it
    /// registered (its creation), and the horizon of its timeout. `None` for
    /// every other operation. The store writes it only when the operation is
    /// inserted, so later swaps carrying it change nothing.
    pub fn wait_registration(&self) -> Result<Option<WaitRegistration>, String> {
        if self.record.kind != OperationKind::Wait {
            return Ok(None);
        }
        let request: CreateOperationRequest =
            serde_json::from_value(self.record.request.clone())
                .map_err(|err| format!("stored operation {} request: {err}", self.record.id))?;
        let CreateOperationRequest::Wait(wait) = request else {
            return Err(format!(
                "operation {} is a wait whose request is not",
                self.record.id
            ));
        };
        let WaitUntil::Event { event, correlation } = &wait.until else {
            return Ok(None);
        };
        let created = parse_instant(&self.record.created_at)
            .map_err(|err| format!("operation {} created_at: {err}", self.record.id))?;
        Ok(Some(WaitRegistration {
            event_name: event.clone(),
            correlation: correlation.clone(),
            registered_at: wait_event_timestamp(created),
            received_before: wait_expiry(self, wait.timeout_seconds)?.map(wait_event_timestamp),
        }))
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
        // A lost execution settles the operation as a stop did while it was
        // written `stopped` (NI-OD5 gives it no outcome of its own).
        SessionStatus::Cancelled | SessionStatus::Stopped | SessionStatus::Interrupted => {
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
            // A session that exhausted its output repair attempts failed
            // because its result never satisfied the declared schema: that is
            // an output-schema violation, typed as one, not a generic failure.
            let code = if observed.failure_reason.as_deref()
                == Some(crate::output_schema::OUTPUT_SCHEMA_UNSATISFIED)
            {
                ContractErrorCode::OutputSchemaViolation
            } else {
                ContractErrorCode::ExecutionFailed
            };
            let error = ContractError::new(
                code,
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

// ---------------------------------------------------------------------------
// GW2: executions (scripts and workflow commands)
// ---------------------------------------------------------------------------

/// How an execution session's run ended, as its executor observed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExecutionOutcome {
    /// The process exited 0. `result` is the JSON it wrote to its output file,
    /// absent when it wrote none.
    Exited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
    },
    /// The process exited non-zero or was killed.
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        detail: String,
    },
    /// The process outlived the operation's timeout and was retired.
    TimedOut { after_seconds: u64 },
    /// The process exited 0 but its output file is not acceptable JSON (not
    /// JSON, or larger than [`MAX_EXECUTION_RESULT_BYTES`]).
    OutputInvalid { detail: String },
    /// What would have run no longer matches the operation's pin; nothing ran.
    AssetMismatch { detail: String },
    /// The process could not be started; nothing ran.
    NotStarted { detail: String },
}

/// An execution session's report, recorded on its operation by the executor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionReport {
    pub session_id: String,
    pub attempt: u32,
    pub outcome: ExecutionOutcome,
    pub reported_at: String,
}

/// Whether `kind` runs as an execution session (a script or a registered
/// workflow command) rather than an agent session or an in-server effect.
pub fn is_execution_kind(kind: ah_rest_api_contract::workflow::OperationKind) -> bool {
    use ah_rest_api_contract::workflow::OperationKind;
    matches!(kind, OperationKind::Script | OperationKind::Workflow)
}

/// Settle `stored` with `result`, checked against `schema` at the operation
/// boundary: a result that does not satisfy it is `output_schema_violation`,
/// and a missing result where a schema demands one is `output_missing`. Both
/// supply no result.
pub fn settle_validated(
    stored: &mut StoredOperation,
    schema: Option<&Value>,
    result: Option<Value>,
    now: &str,
) {
    match (schema, result) {
        (Some(schema), Some(result)) => match crate::output_schema::validate(schema, &result) {
            Ok(()) => succeed(stored, Some(result), now),
            Err(violations) => {
                let error = ContractError::new(
                    ContractErrorCode::OutputSchemaViolation,
                    "the result does not satisfy the operation's outputSchema",
                )
                .with_violations(contract_violations(violations));
                fail(stored, error, now);
            }
        },
        (Some(_), None) => {
            let error = ContractError::new(
                ContractErrorCode::OutputMissing,
                "the execution succeeded without producing the result its outputSchema requires",
            );
            fail(stored, error, now);
        }
        (None, result) => succeed(stored, result, now),
    }
}

/// Fold an execution report into a `running` operation bound to the
/// reporting session. Returns whether anything changed.
///
/// Exiting 0 is not success on its own: the result is validated against the
/// operation's `outputSchema` exactly as a session's is. A report for a
/// session the operation does not bind (an orphan's, or an earlier attempt's)
/// changes nothing.
pub fn settle_from_report(
    stored: &mut StoredOperation,
    output_schema: Option<&Value>,
    now: &str,
) -> bool {
    if stored.record.status != OperationStatus::Running {
        return false;
    }
    let Some(report) = stored.execution_report.clone() else {
        return false;
    };
    if stored.record.session_id.as_deref() != Some(report.session_id.as_str()) {
        return false;
    }
    stored.push_receipt(
        OperationReceiptKind::ExecutionReported,
        &report.session_id,
        report.attempt,
        now,
    );
    stored.push_event(
        OperationEventKind::ExecutionReported,
        now,
        Some(report.attempt),
        Some(report.session_id.clone()),
        Some(describe_outcome(&report.outcome)),
    );
    match report.outcome {
        ExecutionOutcome::Exited { result } => settle_validated(stored, output_schema, result, now),
        ExecutionOutcome::Failed { exit_code, detail } => {
            let code = exit_code
                .map(|code| format!("exit status {code}"))
                .unwrap_or_else(|| "no exit status".to_string());
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!("the execution ended without succeeding ({code}): {detail}"),
            );
            fail(stored, error, now);
        }
        ExecutionOutcome::TimedOut { after_seconds } => {
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!(
                    "execution_timed_out: the execution outlived its {after_seconds} s timeout \
                     and was stopped"
                ),
            );
            fail(stored, error, now);
        }
        ExecutionOutcome::OutputInvalid { detail } => {
            let error = ContractError::new(ContractErrorCode::OutputSchemaViolation, detail);
            fail(stored, error, now);
        }
        ExecutionOutcome::AssetMismatch { detail } => {
            let error = ContractError::new(ContractErrorCode::AssetUnavailable, detail);
            fail(stored, error, now);
        }
        ExecutionOutcome::NotStarted { detail } => {
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!("the execution could not be started: {detail}"),
            );
            fail(stored, error, now);
        }
    }
    true
}

fn describe_outcome(outcome: &ExecutionOutcome) -> String {
    match outcome {
        ExecutionOutcome::Exited { result } => format!(
            "exited 0 {}",
            if result.is_some() {
                "with a result"
            } else {
                "without a result"
            }
        ),
        ExecutionOutcome::Failed { exit_code, .. } => match exit_code {
            Some(code) => format!("exited {code}"),
            None => "ended without an exit status".to_string(),
        },
        ExecutionOutcome::TimedOut { after_seconds } => {
            format!("timed out after {after_seconds} s")
        }
        ExecutionOutcome::OutputInvalid { .. } => "wrote an unacceptable result".to_string(),
        ExecutionOutcome::AssetMismatch { .. } => "refused: the pin no longer matches".to_string(),
        ExecutionOutcome::NotStarted { .. } => "could not be started".to_string(),
    }
}

/// Whether the bound execution of a `running` operation was interrupted:
/// its executor stopped renewing the lease before the run reported.
///
/// * A session nobody has claimed (`queued`) is waiting for an executor, not
///   interrupted.
/// * A lease for the bound session decides by its deadline; it also says
///   whether the run's process had started (`Some(started)`).
/// * With no lease for the bound session, a claimed session (provisioning or
///   running) whose binding is older than one lease period was never renewed
///   by any live executor — a live one renews within a third of the period —
///   and counts as interrupted after it started, the conservative reading.
///
/// Returns `Some(started)` when interrupted.
pub fn execution_interruption(
    stored: &StoredOperation,
    lease: Option<&ah_local_db::ExecutionLease>,
    observed: Option<&ObservedExecution>,
    lease_period: std::time::Duration,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<bool>, String> {
    if stored.record.status != OperationStatus::Running || !is_execution_kind(stored.record.kind) {
        return Ok(None);
    }
    let Some(session_id) = stored.record.session_id.as_deref() else {
        return Ok(None);
    };
    if stored
        .execution_report
        .as_ref()
        .is_some_and(|report| report.session_id == session_id)
    {
        return Ok(None);
    }
    match observed.map(|observed| &observed.status) {
        // Ended (the executor recorded it, or it was stopped): settlement
        // from the session decides, not the lease.
        Some(status) if status.is_terminal() => return Ok(None),
        Some(SessionStatus::Queued) => return Ok(None),
        _ => {}
    }
    if let Some(lease) = lease.filter(|lease| lease.session_id == session_id) {
        let deadline = chrono::DateTime::parse_from_rfc3339(&lease.deadline)
            .map_err(|err| format!("execution lease deadline '{}': {err}", lease.deadline))?
            .with_timezone(&chrono::Utc);
        return Ok((deadline <= now).then_some(lease.started_at.is_some()));
    }
    let bound_at = [
        OperationReceiptKind::SessionDispatched,
        OperationReceiptKind::SessionRecovered,
    ]
    .into_iter()
    .filter_map(|kind| stored.receipt(kind, stored.record.attempts))
    .map(|receipt| receipt.recorded_at.clone())
    .max();
    let Some(bound_at) = bound_at else {
        return Ok(None);
    };
    let bound_at = chrono::DateTime::parse_from_rfc3339(&bound_at)
        .map_err(|err| format!("binding receipt time '{bound_at}': {err}"))?
        .with_timezone(&chrono::Utc);
    let period = chrono::Duration::from_std(lease_period).unwrap_or(chrono::Duration::days(1));
    Ok((bound_at + period <= now).then_some(true))
}

/// What an interrupted execution leads to, given whether its process had
/// started and whether repeating it is declared safe.
///
/// A run that never started repeats nothing, and one declared idempotent may
/// repeat safely: either is attempted again (up to
/// [`MAX_AUTOMATIC_ATTEMPTS`]) by returning the operation to `pending`
/// unbound, so the next step dispatches a new attempt. Any other run may have
/// performed some of its effects: the operation is `blocked` with
/// `effect_ambiguous` until it is reconciled — never retried automatically,
/// and never read as a failure that would invite a blind re-run under a new
/// key.
pub fn apply_interruption(
    stored: &mut StoredOperation,
    started: bool,
    idempotent: bool,
    now: &str,
) {
    let cause = if started {
        "the execution's executor stopped renewing its lease after the run started"
    } else {
        "the execution's executor stopped renewing its lease before the run started"
    };
    interrupt(stored, cause.to_string(), started, idempotent, now);
}

/// [`apply_interruption`] for an execution whose SESSION was ended
/// (`cancelled` or `stopped`) by something other than the operation's own
/// cancel — which settles the operation before it stops the session, so it
/// never reaches here — before its executor reported: a session stop, or an
/// executor (or its replacement) cleaning up a run it no longer owns. The
/// run may have been under way, so it is an interruption, decided exactly as
/// a lapsed lease is: never a cancellation that would read as "nothing
/// happened".
pub fn apply_stopped_execution(
    stored: &mut StoredOperation,
    status: &SessionStatus,
    started: bool,
    idempotent: bool,
    now: &str,
) {
    let cause = format!(
        "the execution's session was {status} {} the run started, before its executor reported",
        if started { "after" } else { "before" }
    );
    interrupt(stored, cause, started, idempotent, now);
}

fn interrupt(
    stored: &mut StoredOperation,
    cause: String,
    started: bool,
    idempotent: bool,
    now: &str,
) {
    let attempt = stored.record.attempts;
    let session_id = stored.record.session_id.clone();
    stored.push_event(
        OperationEventKind::ExecutionInterrupted,
        now,
        Some(attempt),
        session_id.clone(),
        Some(cause),
    );
    if !started || idempotent {
        if attempt >= MAX_AUTOMATIC_ATTEMPTS {
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!(
                    "the execution was interrupted on each of its {attempt} attempts; it is not \
                     attempted again automatically"
                ),
            );
            fail(stored, error, now);
            return;
        }
        schedule_retry(
            stored,
            now,
            if started {
                "the interrupted execution is declared idempotent; attempting it again"
            } else {
                "the interrupted execution never started; attempting it again"
            },
        );
        return;
    }
    let error = ContractError::new(
        ContractErrorCode::EffectAmbiguous,
        format!(
            "attempt {attempt} was interrupted after it started and is not declared idempotent: \
             it may have performed some or all of its effects. Establish what happened and \
             reconcile the operation (performed with its result, or notPerformed to run it again)"
        ),
    );
    stored.settle(OperationStatus::Blocked, Some(error), now);
    stored.push_event(
        OperationEventKind::EffectAmbiguous,
        now,
        Some(attempt),
        session_id,
        None,
    );
}

/// Return an operation to `pending`, unbound, so its next step dispatches a
/// fresh attempt. The previous execution stays in the receipts.
pub fn schedule_retry(stored: &mut StoredOperation, now: &str, detail: &str) {
    let attempt = stored.record.attempts;
    stored.record.status = OperationStatus::Pending;
    stored.record.session_id = None;
    stored.record.error = None;
    stored.record.result = None;
    stored.record.settled_at = None;
    stored.dispatch_claim = None;
    stored.execution_report = None;
    stored.effect_nonce = None;
    stored.push_event(
        OperationEventKind::RetryScheduled,
        now,
        Some(attempt),
        None,
        Some(detail.to_string()),
    );
}

/// Whether `reconcile` may act on `stored`: only an operation blocked on an
/// ambiguous effect.
pub fn reconcile_allowed(stored: &StoredOperation) -> bool {
    stored.record.status == OperationStatus::Blocked
        && stored
            .record
            .error
            .as_ref()
            .is_some_and(|error| error.error == ContractErrorCode::EffectAmbiguous)
}

/// Apply a `reconcile` decision to an operation blocked on an ambiguous
/// effect. `performed` succeeds with the stated result, validated as any
/// result is (a refusal records nothing); `notPerformed` returns the
/// operation to `pending` for another attempt. Either way the decision is a
/// receipt naming the role that made it.
pub fn apply_reconcile(
    stored: &mut StoredOperation,
    decision: &ah_rest_api_contract::workflow::ReconcileOperationRequest,
    output_schema: Option<&Value>,
    role: &str,
    now: &str,
) -> Result<(), ContractError> {
    use ah_rest_api_contract::workflow::ReconcileOperationRequest;
    let attempt = stored.record.attempts;
    match decision {
        ReconcileOperationRequest::Performed { result } => {
            match (output_schema, result.as_ref()) {
                (Some(schema), Some(result)) => crate::output_schema::validate(schema, result)
                    .map_err(|violations| {
                        ContractError::new(
                            ContractErrorCode::OutputSchemaViolation,
                            "the reconciled result does not satisfy the operation's outputSchema",
                        )
                        .with_field("result")
                        .with_violations(contract_violations(violations))
                    })?,
                (Some(_), None) => {
                    return Err(ContractError::new(
                        ContractErrorCode::OutputMissing,
                        "reconciling as performed requires the result the operation's \
                         outputSchema declares",
                    )
                    .with_field("result"));
                }
                (None, _) => {}
            }
            stored.push_receipt(
                OperationReceiptKind::EffectReconciled,
                &format!("manual:{role}"),
                attempt,
                now,
            );
            stored.push_event(
                OperationEventKind::EffectReconciled,
                now,
                Some(attempt),
                stored.record.session_id.clone(),
                Some(format!("reconciled as performed by role '{role}'")),
            );
            succeed(stored, result.clone(), now);
        }
        ReconcileOperationRequest::NotPerformed => {
            stored.push_receipt(
                OperationReceiptKind::EffectReconciled,
                &format!("manual:{role}:not-performed"),
                attempt,
                now,
            );
            stored.push_event(
                OperationEventKind::EffectReconciled,
                now,
                Some(attempt),
                stored.record.session_id.clone(),
                Some(format!("reconciled as not performed by role '{role}'")),
            );
            schedule_retry(
                stored,
                now,
                "reconciled as not performed; attempting it again",
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GW2: waits
// ---------------------------------------------------------------------------

/// Whether a deadline wait's instant has come. A deadline that does not parse
/// is refused when the wait is created, so here it is an error.
pub fn deadline_reached(at: &str, now: chrono::DateTime<chrono::Utc>) -> Result<bool, String> {
    let at = chrono::DateTime::parse_from_rfc3339(at)
        .map_err(|err| format!("wait deadline '{at}' is not RFC 3339: {err}"))?;
    Ok(at.with_timezone(&chrono::Utc) <= now)
}

/// Parse an RFC 3339 instant into UTC.
pub fn parse_instant(text: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&chrono::Utc))
        .map_err(|err| format!("'{text}' is not an RFC 3339 instant: {err}"))
}

/// When a wait registered at `stored.record.created_at` gives up, if it has a
/// `timeout_seconds`. The one definition every check of a wait's timeout
/// uses: the timeout itself, the horizon of the events it may take, and the
/// expiry of the feedback request a human-response wait raises.
pub fn wait_expiry(
    stored: &StoredOperation,
    timeout_seconds: Option<u64>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    let Some(timeout) = timeout_seconds else {
        return Ok(None);
    };
    let created = parse_instant(&stored.record.created_at)
        .map_err(|err| format!("operation created_at: {err}"))?;
    // Validation caps a wait's timeout far below this; the clamp only keeps
    // the arithmetic total.
    let timeout = i64::try_from(timeout).unwrap_or(i64::MAX).min(i64::MAX / 1_000_000);
    created
        .checked_add_signed(chrono::Duration::seconds(timeout))
        .map(Some)
        .ok_or_else(|| format!("wait timeout {timeout} s overflows the calendar"))
}

/// Whether a wait registered at `stored.record.created_at` has outlived
/// `timeout_seconds`.
pub fn wait_expired(
    stored: &StoredOperation,
    timeout_seconds: Option<u64>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<bool, String> {
    Ok(wait_expiry(stored, timeout_seconds)?.is_some_and(|expiry| expiry <= now))
}

/// Settle a wait that reached its timeout first.
pub fn time_out_wait(stored: &mut StoredOperation, timeout_seconds: u64, now: &str) {
    let detail = format!("the wait's condition was not met within {timeout_seconds} s");
    stored.settle(
        OperationStatus::Failed,
        Some(ContractError::new(
            ContractErrorCode::WaitTimedOut,
            detail.clone(),
        )),
        now,
    );
    stored.push_event(
        OperationEventKind::WaitTimedOut,
        now,
        None,
        None,
        Some(detail),
    );
}

/// Move a `pending` wait to `running`: its registration is durable (the
/// operation exists), and from here on its condition is examined.
pub fn register_wait(stored: &mut StoredOperation, condition: &str, now: &str) {
    stored.record.status = OperationStatus::Running;
    stored.record.attempts = 1;
    stored.push_event(
        OperationEventKind::WaitRegistered,
        now,
        Some(1),
        None,
        Some(format!("waiting on {condition}")),
    );
}

/// Settle a wait on another operation from that operation's settled record.
/// Only a success supplies a result; a failure or cancellation of the awaited
/// operation fails the wait, and a blocked or deferred one keeps it waiting.
pub fn settle_operation_wait(
    stored: &mut StoredOperation,
    awaited: &OperationRecord,
    output_schema: Option<&Value>,
    now: &str,
) -> bool {
    match awaited.status {
        OperationStatus::Succeeded => {
            settle_validated(stored, output_schema, awaited.result.clone(), now);
            true
        }
        OperationStatus::Failed | OperationStatus::Cancelled => {
            let error = ContractError::new(
                ContractErrorCode::ExecutionFailed,
                format!(
                    "the awaited operation {} ended {}{}",
                    awaited.id,
                    awaited.status,
                    awaited
                        .error
                        .as_ref()
                        .map(|error| format!(" ({})", error.error))
                        .unwrap_or_default()
                ),
            )
            .with_operation(awaited.id.clone());
            fail(stored, error, now);
            true
        }
        _ => false,
    }
}

/// Whether `cancel` may act on an operation in `status`.
///
/// Anything not yet terminal can be cancelled. A terminal operation cannot be
/// "cancelled" after the fact — that would rewrite a success or a failure.
pub fn cancel_allowed(status: OperationStatus) -> bool {
    !status.is_terminal()
}

/// Whether `resume` may act on `stored`.
///
/// Only work refused before anything started that may fit now: `deferred`
/// (budget), or `blocked` for placement. A failed operation is NOT
/// resumable: outward work defaults to no automatic retry, and re-running it
/// is a new key's decision, made with context the server does not have. Nor
/// is one blocked on an AMBIGUOUS effect: resuming it would repeat an effect
/// that may already have happened, which is exactly what `reconcile` exists
/// to decide.
pub fn resume_allowed(stored: &StoredOperation) -> bool {
    match stored.record.status {
        OperationStatus::Deferred => true,
        OperationStatus::Blocked => !reconcile_allowed(stored),
        _ => false,
    }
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
    is_swept_orphan(
        stored.record.status.as_str(),
        stored.record.session_id.as_deref(),
        session_id,
    )
}

/// [`is_orphan`], decided from an operation's `status` and `bound_session_id`
/// columns alone (`ah_local_db::SweptOperation`), as the cross-organization
/// orphan sweep reads them: it never reads an operation's document.
pub fn is_swept_orphan(status: &str, bound_session_id: Option<&str>, session_id: &str) -> bool {
    status != OperationStatus::Pending.as_str() && bound_session_id != Some(session_id)
}

/// The two points of a dispatch where a server that stops leaves the
/// operation in doubt (see the module docs on the crash window).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DispatchPoint {
    /// The attempt's claim is durable; its session (or effect) does not exist
    /// yet.
    Claimed,
    /// The session exists; the operation has not recorded it.
    SessionCreated,
    /// An in-server effect happened — an integration action was answered (or
    /// went unanswered), a human-response wait's feedback request was raised —
    /// and the operation has not recorded it.
    EffectPerformed,
    /// A wait consumed a buffered event; the operation has not recorded it.
    EventConsumed,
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
/// can. It is compiled with the `test-support` feature — on by default, so the
/// standard build and test commands see it — but only code can install it:
/// [`crate::config::ServerConfig::operation_dispatch_probe`] is not read from
/// the server's configuration file or the environment, and no request reaches
/// it, so it is `None` in every server that is not a test of these races.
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
            agent: None,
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
                pinned: None,
                created_by: OperationCaller {
                    role: "manager".into(),
                    subject: "manager:t".into(),
                },
                created_at: "2026-10-10T00:00:00+00:00".into(),
                updated_at: "2026-10-10T00:00:00+00:00".into(),
                settled_at: None,
            },
            events: Vec::new(),
            dispatch_claim: None,
            next_event_seq: 0,
            stored_revision: None,
            execution_report: None,
            effect_nonce: None,
            nesting: Vec::new(),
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
    #[serial_test::parallel(env)]
    fn digest_ignores_contract_version_and_key_order_but_not_input() {
        let a = normalize_request(&session_request("p")).unwrap();
        let mut bumped = session_request("p");
        let CreateOperationRequest::Session(inner) = &mut bumped else {
            panic!("session_request builds a session request");
        };
        inner.contract_version = 2;
        assert_eq!(normalize_request(&bumped).unwrap().digest, a.digest);
        assert_ne!(
            normalize_request(&session_request("q")).unwrap().digest,
            a.digest
        );
        assert_eq!(a.value["kind"], "session");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn oversized_requests_are_refused() {
        let huge = "x".repeat(MAX_OPERATION_REQUEST_BYTES + 1);
        let err = normalize_request(&session_request(&huge)).unwrap_err();
        assert_eq!(err.error, ContractErrorCode::InvalidOperation);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn lifecycle_transitions() {
        use OperationStatus::*;
        for status in [Pending, Running, Blocked, Deferred] {
            assert!(cancel_allowed(status));
        }
        for status in [Succeeded, Failed, Cancelled] {
            assert!(!cancel_allowed(status));
            assert!(!resume_allowed(&stored(status)));
        }
        let mut placement = stored(Blocked);
        placement.record.error = Some(ContractError::new(
            ContractErrorCode::PlacementUnsatisfied,
            "no windows",
        ));
        assert!(resume_allowed(&placement) && resume_allowed(&stored(Deferred)));
        assert!(!reconcile_allowed(&placement));
        assert!(!resume_allowed(&stored(Pending)) && !resume_allowed(&stored(Running)));
        // An ambiguous effect is reconciled, never resumed blind.
        let mut ambiguous = stored(Blocked);
        ambiguous.record.error = Some(ContractError::new(
            ContractErrorCode::EffectAmbiguous,
            "may have run",
        ));
        assert!(!resume_allowed(&ambiguous));
        assert!(reconcile_allowed(&ambiguous));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_the_bound_session_executes_an_operation_past_pending() {
        use OperationStatus::*;
        // The sweep decides from the row's columns; the answer must be the
        // one the document gives.
        let decide = |op: &StoredOperation, session: &str| {
            let row = op.to_row().expect("row");
            let by_columns = is_swept_orphan(&row.status, row.session_id.as_deref(), session);
            assert_eq!(by_columns, is_orphan(op, session), "{}", op.record.status);
            by_columns
        };
        // `stored` binds `s-1`.
        for status in [Running, Succeeded, Failed, Cancelled, Blocked, Deferred] {
            let op = stored(status);
            assert!(!decide(&op, "s-1"), "{status}: the bound session");
            assert!(decide(&op, "s-2"), "{status}: a labelled loser");
        }
        // A settled operation with no execution at all: every labelled
        // session is a loser.
        let mut cancelled = stored(Cancelled);
        cancelled.record.session_id = None;
        assert!(decide(&cancelled, "s-1"));
        // Pending: the labelled session may be the one recovery binds next.
        let mut pending = stored(Pending);
        pending.record.session_id = None;
        assert!(!decide(&pending, "s-2"));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    fn script_op(status: OperationStatus) -> StoredOperation {
        let mut op = stored(status);
        op.record.kind = OperationKind::Script;
        op
    }

    fn report(session: &str, outcome: ExecutionOutcome) -> ExecutionReport {
        ExecutionReport {
            session_id: session.into(),
            attempt: 1,
            outcome,
            reported_at: "2026-10-10T00:00:05+00:00".into(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn execution_reports_settle_with_the_boundary_checks_of_a_session() {
        let schema = json!({"type": "object", "required": ["ok"]});
        let cases = [
            (
                ExecutionOutcome::Exited {
                    result: Some(json!({"ok": true})),
                },
                OperationStatus::Succeeded,
                None,
            ),
            (
                ExecutionOutcome::Exited {
                    result: Some(json!({"nope": 1})),
                },
                OperationStatus::Failed,
                Some(ContractErrorCode::OutputSchemaViolation),
            ),
            // Exit 0 alone certifies nothing: the declared result is missing.
            (
                ExecutionOutcome::Exited { result: None },
                OperationStatus::Failed,
                Some(ContractErrorCode::OutputMissing),
            ),
            (
                ExecutionOutcome::Failed {
                    exit_code: Some(3),
                    detail: "boom".into(),
                },
                OperationStatus::Failed,
                Some(ContractErrorCode::ExecutionFailed),
            ),
            (
                ExecutionOutcome::TimedOut { after_seconds: 2 },
                OperationStatus::Failed,
                Some(ContractErrorCode::ExecutionFailed),
            ),
            (
                ExecutionOutcome::OutputInvalid {
                    detail: "not JSON".into(),
                },
                OperationStatus::Failed,
                Some(ContractErrorCode::OutputSchemaViolation),
            ),
            (
                ExecutionOutcome::AssetMismatch {
                    detail: "changed".into(),
                },
                OperationStatus::Failed,
                Some(ContractErrorCode::AssetUnavailable),
            ),
            (
                ExecutionOutcome::NotStarted {
                    detail: "no node".into(),
                },
                OperationStatus::Failed,
                Some(ContractErrorCode::ExecutionFailed),
            ),
        ];
        for (outcome, status, code) in cases {
            let mut op = script_op(OperationStatus::Running);
            op.execution_report = Some(report("s-1", outcome.clone()));
            assert!(
                settle_from_report(&mut op, Some(&schema), "t1"),
                "{outcome:?}"
            );
            assert_eq!(op.record.status, status, "{outcome:?}");
            assert_eq!(
                op.record.error.as_ref().map(|e| e.error),
                code,
                "{outcome:?}"
            );
            assert_eq!(
                op.record.result.is_some(),
                status == OperationStatus::Succeeded,
                "{outcome:?}"
            );
            assert_eq!(
                op.record.receipts.last().map(|r| r.kind),
                Some(OperationReceiptKind::ExecutionReported)
            );
        }
        let mut timed_out = script_op(OperationStatus::Running);
        timed_out.execution_report = Some(report(
            "s-1",
            ExecutionOutcome::TimedOut { after_seconds: 2 },
        ));
        settle_from_report(&mut timed_out, None, "t1");
        assert!(
            timed_out.record.error.unwrap().detail.contains("execution_timed_out"),
            "the timeout is named"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_report_of_a_session_the_operation_does_not_bind_changes_nothing() {
        let mut op = script_op(OperationStatus::Running);
        op.execution_report = Some(report(
            "s-orphan",
            ExecutionOutcome::Exited { result: None },
        ));
        assert!(!settle_from_report(&mut op, None, "t1"));
        assert_eq!(op.record.status, OperationStatus::Running);
        let mut pending = script_op(OperationStatus::Pending);
        pending.execution_report = Some(report("s-1", ExecutionOutcome::Exited { result: None }));
        assert!(!settle_from_report(&mut pending, None, "t1"));
    }

    fn lease(
        session: &str,
        deadline: chrono::DateTime<chrono::Utc>,
        started: bool,
    ) -> ah_local_db::ExecutionLease {
        ah_local_db::ExecutionLease {
            session_id: session.into(),
            owner: "exec-a".into(),
            deadline: deadline.to_rfc3339(),
            started_at: started.then(|| "2026-10-10T00:00:01+00:00".to_string()),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn interruption_is_read_from_the_lease_of_the_bound_session() {
        let now = chrono::Utc::now();
        let period = std::time::Duration::from_secs(30);
        let running = observed(SessionStatus::Running, None);
        let op = script_op(OperationStatus::Running);
        let live = lease("s-1", now + chrono::Duration::seconds(10), true);
        assert_eq!(
            execution_interruption(&op, Some(&live), Some(&running), period, now).unwrap(),
            None
        );
        let lapsed = lease("s-1", now - chrono::Duration::seconds(1), true);
        assert_eq!(
            execution_interruption(&op, Some(&lapsed), Some(&running), period, now).unwrap(),
            Some(true)
        );
        let never_started = lease("s-1", now - chrono::Duration::seconds(1), false);
        assert_eq!(
            execution_interruption(&op, Some(&never_started), Some(&running), period, now).unwrap(),
            Some(false)
        );
        // A queued session waits for an executor; an ended one settles from
        // the session; a reported run is settled from its report.
        for status in [SessionStatus::Queued, SessionStatus::Completed] {
            assert_eq!(
                execution_interruption(
                    &op,
                    Some(&lapsed),
                    Some(&observed(status, None)),
                    period,
                    now
                )
                .unwrap(),
                None
            );
        }
        let mut reported = op.clone();
        reported.execution_report = Some(report("s-1", ExecutionOutcome::Exited { result: None }));
        assert_eq!(
            execution_interruption(&reported, Some(&lapsed), Some(&running), period, now).unwrap(),
            None
        );
        // A lease for another session is no lease: the binding's age decides.
        let mut bound = op.clone();
        bound.push_receipt(
            OperationReceiptKind::SessionDispatched,
            "s-1",
            1,
            &(now - chrono::Duration::seconds(60)).to_rfc3339(),
        );
        let other = lease("s-other", now + chrono::Duration::seconds(10), true);
        assert_eq!(
            execution_interruption(&bound, Some(&other), Some(&running), period, now).unwrap(),
            Some(true)
        );
        let mut fresh = op.clone();
        fresh.push_receipt(
            OperationReceiptKind::SessionDispatched,
            "s-1",
            1,
            &now.to_rfc3339(),
        );
        assert_eq!(
            execution_interruption(&fresh, None, Some(&running), period, now).unwrap(),
            None
        );
        // A session operation is never judged by an execution lease.
        let session = stored(OperationStatus::Running);
        assert_eq!(
            execution_interruption(&session, Some(&lapsed), Some(&running), period, now).unwrap(),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_interrupted_run_is_retried_only_when_repeating_it_is_safe() {
        // Started and not idempotent: an ambiguous effect, blocked.
        let mut ambiguous = script_op(OperationStatus::Running);
        apply_interruption(&mut ambiguous, true, false, "t1");
        assert_eq!(ambiguous.record.status, OperationStatus::Blocked);
        assert_eq!(
            ambiguous.record.error.as_ref().unwrap().error,
            ContractErrorCode::EffectAmbiguous
        );
        assert!(reconcile_allowed(&ambiguous) && !resume_allowed(&ambiguous));
        // Never started, or declared idempotent: attempted again, unbound.
        for (started, idempotent) in [(false, false), (true, true)] {
            let mut retried = script_op(OperationStatus::Running);
            apply_interruption(&mut retried, started, idempotent, "t1");
            assert_eq!(retried.record.status, OperationStatus::Pending);
            assert!(retried.record.session_id.is_none());
            assert_eq!(
                retried.events.last().unwrap().kind,
                OperationEventKind::RetryScheduled
            );
        }
        // ... but not forever.
        let mut exhausted = script_op(OperationStatus::Running);
        exhausted.record.attempts = MAX_AUTOMATIC_ATTEMPTS;
        apply_interruption(&mut exhausted, true, true, "t1");
        assert_eq!(exhausted.record.status, OperationStatus::Failed);
    }

    /// A run whose session something else ended (a session stop, an
    /// executor cleaning up a run it no longer owns) is an interruption, not
    /// a cancellation: a started non-idempotent run is an ambiguous effect.
    #[test]
    #[serial_test::parallel(env)]
    fn a_run_whose_session_was_stopped_under_it_is_an_interruption() {
        let mut ambiguous = script_op(OperationStatus::Running);
        apply_stopped_execution(&mut ambiguous, &SessionStatus::Cancelled, true, false, "t1");
        assert_eq!(ambiguous.record.status, OperationStatus::Blocked);
        assert_eq!(
            ambiguous.record.error.as_ref().unwrap().error,
            ContractErrorCode::EffectAmbiguous
        );
        let interrupted = ambiguous
            .events
            .iter()
            .find(|event| event.kind == OperationEventKind::ExecutionInterrupted)
            .expect("the interruption is recorded");
        assert!(
            interrupted.detail.as_deref().is_some_and(|detail| detail.contains("cancelled")),
            "{interrupted:?}"
        );
        for (started, idempotent) in [(false, false), (true, true)] {
            let mut retried = script_op(OperationStatus::Running);
            apply_stopped_execution(
                &mut retried,
                &SessionStatus::Stopped,
                started,
                idempotent,
                "t1",
            );
            assert_eq!(retried.record.status, OperationStatus::Pending);
            assert!(retried.record.session_id.is_none());
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reconcile_settles_performed_with_a_validated_result_or_retries() {
        use ah_rest_api_contract::workflow::ReconcileOperationRequest;
        let schema = json!({"type": "object", "required": ["id"]});
        let blocked = || {
            let mut op = script_op(OperationStatus::Running);
            apply_interruption(&mut op, true, false, "t1");
            op
        };
        let mut performed = blocked();
        let refused = apply_reconcile(
            &mut performed,
            &ReconcileOperationRequest::Performed {
                result: Some(json!({"nope": 1})),
            },
            Some(&schema),
            "manager",
            "t2",
        )
        .unwrap_err();
        assert_eq!(refused.error, ContractErrorCode::OutputSchemaViolation);
        assert_eq!(
            performed.record.status,
            OperationStatus::Blocked,
            "a refusal records nothing"
        );
        let missing = apply_reconcile(
            &mut performed,
            &ReconcileOperationRequest::Performed { result: None },
            Some(&schema),
            "manager",
            "t2",
        )
        .unwrap_err();
        assert_eq!(missing.error, ContractErrorCode::OutputMissing);
        apply_reconcile(
            &mut performed,
            &ReconcileOperationRequest::Performed {
                result: Some(json!({"id": 7})),
            },
            Some(&schema),
            "manager",
            "t2",
        )
        .unwrap();
        assert_eq!(performed.record.status, OperationStatus::Succeeded);
        assert_eq!(performed.record.result, Some(json!({"id": 7})));
        let receipt = performed.record.receipts.last().unwrap();
        assert_eq!(receipt.kind, OperationReceiptKind::EffectReconciled);
        assert_eq!(receipt.reference, "manual:manager");

        let mut not_performed = blocked();
        apply_reconcile(
            &mut not_performed,
            &ReconcileOperationRequest::NotPerformed,
            Some(&schema),
            "supervisor",
            "t2",
        )
        .unwrap();
        assert_eq!(not_performed.record.status, OperationStatus::Pending);
        assert!(not_performed.record.error.is_none() && not_performed.record.session_id.is_none());
        assert_eq!(
            not_performed.record.receipts.last().unwrap().reference,
            "manual:supervisor:not-performed"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn waits_reach_deadlines_time_out_and_follow_awaited_operations() {
        let now = chrono::Utc::now();
        assert!(deadline_reached(&(now - chrono::Duration::seconds(1)).to_rfc3339(), now).unwrap());
        assert!(
            !deadline_reached(&(now + chrono::Duration::seconds(5)).to_rfc3339(), now).unwrap()
        );
        assert!(deadline_reached("tomorrow", now).is_err());

        let mut wait = stored(OperationStatus::Pending);
        wait.record.kind = OperationKind::Wait;
        wait.record.created_at = (now - chrono::Duration::seconds(10)).to_rfc3339();
        assert!(!wait_expired(&wait, None, now).unwrap());
        assert!(!wait_expired(&wait, Some(60), now).unwrap());
        assert!(wait_expired(&wait, Some(5), now).unwrap());
        register_wait(&mut wait, "event 'approval'", "t1");
        assert_eq!(wait.record.status, OperationStatus::Running);
        time_out_wait(&mut wait, 5, "t2");
        assert_eq!(wait.record.status, OperationStatus::Failed);
        assert_eq!(
            wait.record.error.as_ref().unwrap().error,
            ContractErrorCode::WaitTimedOut
        );

        let mut awaited = stored(OperationStatus::Running).record;
        let mut waiting = stored(OperationStatus::Running);
        assert!(!settle_operation_wait(&mut waiting, &awaited, None, "t1"));
        awaited.status = OperationStatus::Blocked;
        assert!(!settle_operation_wait(&mut waiting, &awaited, None, "t1"));
        awaited.status = OperationStatus::Succeeded;
        awaited.result = Some(json!({"verdict": "clean"}));
        assert!(settle_operation_wait(&mut waiting, &awaited, None, "t1"));
        assert_eq!(waiting.record.result, Some(json!({"verdict": "clean"})));
        let mut failing = stored(OperationStatus::Running);
        awaited.status = OperationStatus::Failed;
        assert!(settle_operation_wait(&mut failing, &awaited, None, "t1"));
        assert_eq!(failing.record.status, OperationStatus::Failed);
        assert!(failing.record.result.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn exhausted_repairs_are_an_output_schema_violation() {
        let mut op = stored(OperationStatus::Running);
        let observed = ObservedExecution {
            status: SessionStatus::Failed,
            result: None,
            failure_reason: Some(crate::output_schema::OUTPUT_SCHEMA_UNSATISFIED.into()),
        };
        settle_from_session(&mut op, None, &observed, "t1");
        assert_eq!(
            op.record.error.unwrap().error,
            ContractErrorCode::OutputSchemaViolation
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn server_state_rides_in_the_document_but_never_on_the_wire_record() {
        let mut op = script_op(OperationStatus::Running);
        op.execution_report = Some(report("s-1", ExecutionOutcome::Exited { result: None }));
        op.effect_nonce = Some("nonce-1".into());
        let row = op.to_row().unwrap();
        let back = StoredOperation::from_row(row).unwrap();
        assert_eq!(back.execution_report, op.execution_report);
        assert_eq!(back.effect_nonce.as_deref(), Some("nonce-1"));
        let wire = serde_json::to_string(&back.record).unwrap();
        assert!(!wire.contains("nonce-1") && !wire.contains("executionReport"));
    }
}
