// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server error types and handling

use ah_rest_api_contract::ProblemDetails;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use tungstenite;

/// Server result type
pub type ServerResult<T> = Result<T, ServerError>;

/// Server error types
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("Database error: {0}")]
    Database(#[from] ah_local_db::Error),

    #[error("Authentication error: {0}")]
    Auth(String),

    #[error("Authorization error: {0}")]
    Authorization(String),

    #[error("Validation error: {0}")]
    Validation(#[from] validator::ValidationErrors),

    #[error("Session not found: {0}")]
    SessionNotFound(String),

    #[error("Task not found: {0}")]
    TaskNotFound(String),

    #[error("Feedback request not found: {0}")]
    FeedbackNotFound(String),

    #[error("Login request not found: {0}")]
    LoginNotFound(String),

    #[error("Invalid request: {0}")]
    BadRequest(String),

    #[error("Forbidden: {0}")]
    Forbidden(String),

    /// The capability policy denies the step (`specs/Interactive-Login-Requests.md`
    /// APR-AREQ7, APR-AREQ11): `403` with problem type `capability-denied`,
    /// naming the capability and the key. No request was raised.
    #[error("Capability denied: {0}")]
    CapabilityDenied(String),

    /// The capability policy denies a connector call
    /// (`specs/Department-SaaS-Connectors.md` § "What each effect does to a
    /// connector call"): `403` with problem type `capability-denied`, as
    /// [`ServerError::CapabilityDenied`], and with the capability, the key
    /// and the policy revision also as members of the problem's `errors`
    /// ([`ah_rest_api_contract::DENIED_CAPABILITY_MEMBER`],
    /// [`ah_rest_api_contract::DENIED_KEY_MEMBER`],
    /// [`ah_rest_api_contract::POLICY_REVISION_MEMBER`]), so the Connector
    /// Tool Gateway reads the revision without parsing the detail
    /// (APR-AREQ11). No proposal was held.
    #[error("Capability denied: {detail}")]
    ConnectorCapabilityDenied {
        /// The refusal, naming the capability and the key.
        detail: String,
        /// The capability denied.
        capability: String,
        /// The key (or source) that denied it.
        key: String,
        /// The policy revision it was denied under.
        policy_revision: u64,
    },

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    #[error("Structured prompt unavailable: {0}")]
    StructuredPromptUnavailable(String),

    #[error("Gone: {0}")]
    Gone(String),

    #[error("Precondition failed: {0}")]
    PreconditionFailed(String),

    #[error("Precondition failed: {detail}")]
    PreconditionFailedWithDetails {
        detail: String,
        current_head: String,
        current_head_content: String,
        expected_head: String,
    },

    /// The request is well-formed but its content cannot be acted on (an
    /// execution profile that does not resolve to a launchable contract).
    #[error("Unprocessable entity: {0}")]
    UnprocessableEntity(String),

    #[error("Unsupported media type: {0}")]
    UnsupportedMediaType(String),

    #[error("Payload too large: {0}")]
    PayloadTooLarge(String),

    #[error("Service unavailable: {0}")]
    ServiceUnavailable(String),

    /// The chat history cannot be read or written because its master key
    /// cannot be loaded (`specs/Encrypted-Chat-History-Database.md`
    /// § "Key storage"). The detail carries the reason; the response is `503`
    /// with problem type `…/errors/history-unavailable`, so clients can tell
    /// it from a generic outage.
    #[error("History unavailable: {0}")]
    HistoryUnavailable(String),

    /// A data endpoint (`crate::data_auth`) was called without a data
    /// credential: no session capability token, no UI credential and no
    /// validated REST credential. `401`, problem type
    /// `…/errors/data-auth-required`
    /// (`specs/Sensitive-Data-Sources.md` § "Daemon authentication").
    #[error("Data endpoint authentication required: {0}")]
    DataAuthRequired(String),

    /// A session capability token reached a data endpoint whose sources it
    /// does not list. `403`, problem type `…/errors/data-source-not-granted`.
    #[error("Data source not granted: {0}")]
    DataSourceNotGranted(String),

    /// SDS7: the session's LLM account is outside a data source's allowed
    /// providers or accounts, or the source's sets do not intersect what the
    /// session already read. `403`, problem type
    /// `…/errors/disjoint-data-source-policy`
    /// (`specs/Sensitive-Data-Sources.md` § "Session availability").
    #[error("{0}")]
    DisjointDataSourcePolicy(String),

    /// A human UI's content read needs a step-up first: its read budget is
    /// exhausted, or the source is `human-access = "step-up"`
    /// (`crate::data_access`). `403`, problem type `…/errors/step-up-required`,
    /// with the usable methods in `errors.stepUpMethods`.
    #[error("Step-up required: {reason}")]
    StepUpRequired {
        reason: String,
        methods: Vec<String>,
    },

    /// A principal that cannot step up (an agent session, a REST client, or a
    /// human already stepped up) exhausted its read budget. `429`, problem type
    /// `…/errors/read-budget-exhausted`, with `errors.retryAfterSeconds` when
    /// the read will fit again.
    #[error("Read budget exhausted: {reason}")]
    ReadBudgetExhausted {
        reason: String,
        retry_after_secs: Option<u64>,
    },

    /// A step-up proof did not verify. `403`, problem type
    /// `…/errors/step-up-failed`.
    #[error("Step-up failed: {0}")]
    StepUpFailed(String),

    /// Too many step-up attempts failed recently. `429`, problem type
    /// `…/errors/step-up-locked-out`.
    #[error("Step-up locked out for {retry_after_secs}s")]
    StepUpLockedOut { retry_after_secs: u64 },

    #[error("Internal server error: {0}")]
    Internal(String),

    /// A context-breakdown request that failed with one of the codes of
    /// `specs/REST-Service/API.md` § Context Breakdown. Rendered as a
    /// Problem+JSON body with the extra `code` (and `reason`,
    /// `latestRequestId`, `retryAfterSeconds` where the code has them).
    #[error("Context breakdown: {}", .0.detail)]
    ContextBreakdown(Box<ContextBreakdownError>),

    /// Fixed inspection diagnostics and workspace-relative repository names;
    /// never pass Git stderr, credentials or arbitrary internal errors here.
    #[error("Session inspection incomplete: {0}")]
    SessionInspectionIncomplete(String),

    /// A live session's Git capture did not finish within the answer
    /// deadline (`specs/CLI/session.md` § "ah session files/file/diff").
    /// Retryable: `503` with `Retry-After`, problem type
    /// `…/errors/inspection-in-progress` and `code: "inspection_in_progress"`.
    #[error("Session inspection in progress; retry after {retry_after_secs}s")]
    InspectionInProgress { retry_after_secs: u64 },

    /// A message a session sends as itself, past its own or its target's
    /// bound (ANC-AREQ7, `specs/REST-Service/API.md` § Send Prompt, "A session
    /// as the sender"): `429` with `Retry-After` and
    /// `code: "session_message_bound"`. Nothing was recorded.
    #[error(
        "too many messages from this session, or to that one, in the last minute; nothing was \
         sent; retry after {retry_after_secs}s"
    )]
    SessionMessageBound { retry_after_secs: u64 },

    /// A usage post's item that is malformed (`POST /api/v1/llm-proxy/usage`,
    /// `specs/REST-Service/API.md`): `400` with `code:
    /// "llm_usage_item_invalid"` and `itemIndex`, the item's position in the
    /// batch. `reason` names the field and the rule, never the record's
    /// content. The remote proxy splits a refused batch to isolate the item.
    #[error("usage item {index} is invalid: {reason}")]
    UsageItemInvalid { index: usize, reason: String },

    /// A usage post the hub could not commit in time, or did not try because
    /// its writers were saturated (`POST /api/v1/llm-proxy/usage`, "Stored
    /// records"; LLM-Request-Capture.md LRC-AREQ7): `503`, or `429` when
    /// `saturated`, with `Retry-After`. Both are transient to the proxy, which
    /// keeps the items and posts them again; a busy hub never answers a final
    /// `4xx`, which would make the proxy drop the batch.
    #[error("the hub could not store the usage records now; retry after {retry_after_secs}s")]
    UsageStoreBusy {
        saturated: bool,
        retry_after_secs: u64,
    },

    /// A task creation whose one-off LLM provider key cannot be held because
    /// the vault is locked (Agent Session Supervision §3.1 rule 3;
    /// `specs/REST-Service/API.md` § "Create Task / Session: a one-off
    /// provider key"): `423 Locked`, problem type `…/errors/vault-locked`
    /// and `code: "vault-locked"`, the detail the unlock message
    /// ([`crate::session_credentials::locked_vault_refusal`], which holds no
    /// secret). Nothing of the task was created.
    #[error("{0}")]
    VaultLocked(String),

    #[error("Rate limited")]
    RateLimited,

    #[error("Too many requests: {0}")]
    TooManyRequests(String),

    /// The task's spend ceiling would not cover this work
    /// (`Task-Orchestration-SDK.md` §"Spend budget", M17).
    ///
    /// Its own variant rather than a [`ServerError::TooManyRequests`] string for
    /// two reasons, and both are load-bearing:
    ///
    /// 1. The `429` body has to carry `{remaining, required}` as NUMBERS, and
    ///    `ProblemDetails` can only carry strings.
    /// 2. The task-graph scheduler has to tell "this node could not be FUNDED"
    ///    from "this node could not be STARTED". The first is `deferred`; the
    ///    second is a node failure that goes through `onFailure`. Discriminating
    ///    on a message substring would make `deferred` mean whatever a future
    ///    error string happened to say.
    ///
    /// Boxed because the refusal also carries the tripped scope, window, limit
    /// and spend (80 bytes more on a 64-bit target). Unboxed, it made it the
    /// largest variant, and so grew every `ServerResult` temporary in every
    /// handler's debug-build poll frame. That pushed request paths past their
    /// thread's 2 MiB stack
    /// (`issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org`).
    #[error("{0}")]
    BudgetExhausted(Box<crate::budget::BudgetRefusal>),

    #[error("Not implemented: {0}")]
    NotImplemented(String),

    #[error("Fleet requirements cannot be satisfied")]
    FleetRequirementsUnmet(ah_rest_api_contract::FleetRequirementsError),

    /// No executor in the task's fleet satisfies the work's declared
    /// `requires` (M19, `Task-Orchestration-SDK.md` §"Requirements, not
    /// resources").
    ///
    /// Its own variant rather than a `Conflict(String)` for the same reason
    /// [`ServerError::BudgetExhausted`] has one: the body has to carry the
    /// UNMET FEATURES as data. A Manager told only "placement failed" learns
    /// nothing it can act on, and the whole point of letting a node say
    /// `os.windows` is that being told `os.windows` is missing beats silently
    /// landing on Linux and reporting the failure as a code defect.
    ///
    /// The task-graph scheduler also has to tell this apart from a generic
    /// start failure, and discriminating on a message substring would make
    /// the distinction mean whatever a future error string happened to say.
    #[error("no executor satisfies the required features ({} reason(s))", unmet.len())]
    NoMatchingExecutor {
        /// Deduplicated union of failure reasons across every considered
        /// executor, sorted by feature name then reason.
        unmet: Vec<ah_local_db::placement::UnmetFeatureReason>,
    },

    /// A single-user server could not place work on any of its connected
    /// enrolled executors (`specs/Self-Hosted-Fleet.md` §3.4: "an
    /// unsatisfiable request fails listing the connected executors").
    ///
    /// Separate from [`ServerError::NoMatchingExecutor`] on purpose. That
    /// refusal names requirements and never executors, because in a hosted
    /// deployment the candidate set is an organization's or a team's fleet and
    /// the refusal must not disclose it. A single-user deployment has one
    /// principal who owns every executor, and for that person the list of what
    /// IS connected, and what each advertises, is the remedy: it says whether
    /// to fix the request or enroll a machine. Rendered as a `409` problem
    /// document whose `errors` carry the list as data
    /// (`connectedExecutors`, `unmet`).
    #[error("{detail}")]
    ExecutorPlacementRefused {
        /// One human sentence naming what was asked and what is connected.
        detail: String,
        /// `<executor id> [<feature>, …]` per connected executor, sorted.
        connected_executors: Vec<String>,
        /// `<feature>: <reason>` per unmet requirement (empty when the
        /// request named an executor that is not connected).
        unmet: Vec<String>,
    },

    /// Admission refused the launch's execution contract
    /// (`specs/Execution-Profiles.md` § "Admission"): a dependency outside the
    /// repository grant, a credential the contract does not release, an
    /// untrusted layer setting a confinement field, a child widening its
    /// parent's envelope. Its own variant because the body carries the
    /// field-level diagnostics as data (`422`), each naming its field, code
    /// and origins.
    #[error(
        "the launch was not admitted: {}",
        crate::admission::describe(diagnostics)
    )]
    AdmissionRefused {
        /// Every diagnostic that refused it.
        diagnostics: Vec<ah_rest_api_contract::FieldDiagnostic>,
    },

    /// Hosted work could not be placed because the only executors that could
    /// take it are managed hosts that take no hosted work as they stand
    /// (Executor-Enrollment §3.1.1, K2, decisions D4 and D6). Rendered as
    /// `409 {"error": <code>, "detail": …}` with the refusal's stable code
    /// (`managed_windows_host_not_single_principal`,
    /// `managed_host_sessions_not_isolated`), so a caller can tell it from a
    /// fleet that lacks a capability.
    #[error("{detail}")]
    ManagedHostRefused {
        /// The refusal's stable code.
        code: &'static str,
        /// One sentence saying why.
        detail: String,
    },

    /// A budget approval or a resume of a budget-paused session refused
    /// (`crate::budget_approval`, `specs/Spend-Circuit-Breakers.md`
    /// § "Authority Check and Audit Trail"). Rendered with its own body,
    /// `{"error": <code>, "detail": …, "nextApprover"?: …}`, so a caller
    /// reads the code (`spend_envelope_exceeded`, …) and who to ask instead
    /// as data.
    #[error("{}", body.detail)]
    SpendApproval {
        /// `403`, `409` or `422`.
        status: StatusCode,
        /// The refusal.
        body: Box<ah_rest_api_contract::SpendApprovalErrorBody>,
    },

    /// The executor that holds a hosted session's workspace (or a hosted
    /// task's `.ah/` state) is not connected, or did not answer
    /// (`specs/Hosted-Tenant-Isolation.md` §"The server's own filesystem").
    ///
    /// Its own variant, rendered as `503 {"code": "executor_unavailable", …}`,
    /// because a hosted server never falls back to its own disk: the caller
    /// must be able to tell "retry when the executor is back" from every
    /// other failure without parsing prose.
    #[error("executor {executor_id} is unavailable: {detail}")]
    ExecutorUnavailable {
        /// The organization's executor that holds the workspace.
        executor_id: String,
        /// Why it cannot serve the request now.
        detail: String,
    },

    /// A connected server refused what the daemon relayed to it
    /// (Self-Hosted-Fleet M14, [`crate::fleet_upstream`]): its status and
    /// problem document are relayed, the detail prefixed with the server's
    /// catalog name, so a placement refusal (`409`, with its
    /// `connectedExecutors`) reaches the local WebUI as the server said it.
    #[error("the connected server '{server}' answered {status}: {}", problem.detail)]
    UpstreamRefused {
        /// The catalog name.
        server: String,
        /// The server's HTTP status.
        status: u16,
        /// The server's problem document.
        problem: Box<ah_rest_api_contract::ProblemDetails>,
    },
}

/// A failed context-breakdown request (`specs/REST-Service/API.md` § Context
/// Breakdown): the code, the code's own fields and a sentence for the problem
/// document's `detail`. Never text of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBreakdownError {
    /// The error code (its status is the response's).
    pub code: ah_rest_api_contract::ContextBreakdownErrorCode,
    /// Why the body is unavailable (`410`).
    pub reason: Option<ah_rest_api_contract::ContextBodyUnavailableReason>,
    /// The request the holder keeps (`409`).
    pub latest_request_id: Option<String>,
    /// Seconds until the caller may ask again (`429`).
    pub retry_after_secs: Option<u64>,
    /// One sentence for the problem document.
    pub detail: String,
}

impl ContextBreakdownError {
    /// An error of `code` with `detail` and no extra fields.
    pub fn new(
        code: ah_rest_api_contract::ContextBreakdownErrorCode,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code,
            reason: None,
            latest_request_id: None,
            retry_after_secs: None,
            detail: detail.into(),
        }
    }
}

impl From<ContextBreakdownError> for ServerError {
    fn from(error: ContextBreakdownError) -> Self {
        ServerError::ContextBreakdown(Box::new(error))
    }
}

/// The `detail` of [`ServerError::InspectionInProgress`]: what `ah session
/// files|file|diff` print for it.
pub const INSPECTION_IN_PROGRESS_DETAIL: &str =
    "the session's changes are still being captured; retry shortly";

/// The `422` body for [`ServerError::AdmissionRefused`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AdmissionRefusedBody {
    /// Stable machine-readable code (`admission_refused`).
    pub error: String,
    /// One line naming every refusal.
    pub detail: String,
    /// The field-level diagnostics.
    pub diagnostics: Vec<ah_rest_api_contract::FieldDiagnostic>,
}

/// The `503` body for [`ServerError::ExecutorUnavailable`]: the same `code`
/// key as the `executor_unreachable` body of the executor-routed session routes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExecutorUnavailableBody {
    /// Always `executor_unavailable`.
    pub code: String,
    /// The organization's executor that holds the workspace.
    pub executor: String,
    /// Why it cannot serve the request now.
    pub detail: String,
}

/// The `409` body for [`ServerError::ManagedHostRefused`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ManagedHostRefusedBody {
    /// The refusal's stable code.
    pub error: String,
    /// Why the work was not placed.
    pub detail: String,
}

impl From<ah_local_db::placement::ManagedHostRefusal> for ServerError {
    fn from(refusal: ah_local_db::placement::ManagedHostRefusal) -> Self {
        ServerError::ManagedHostRefused {
            code: refusal.code(),
            detail: format!("Cannot place this session: {}", refusal.detail()),
        }
    }
}

/// The `409` body for [`ServerError::NoMatchingExecutor`].
///
/// Mirrors `POST /executor-features/placement-dryrun`'s error shape so a
/// caller that already parses one parses the other — the two are answers to
/// the same question asked before and during a spawn.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NoMatchingExecutorBody {
    /// Stable machine-readable code.
    pub error: &'static str,
    /// Why each considered executor was rejected.
    pub unmet: Vec<ah_local_db::placement::UnmetFeatureReason>,
}

impl ServerError {
    /// Convert error to Problem+JSON response
    pub fn to_problem(&self) -> ProblemDetails {
        match self {
            // A write the row's current state refused (decided by the write's
            // own predicate, `ah_local_db::Error::Conflict`) is the caller's
            // conflict, not a server failure.
            ServerError::Database(ah_local_db::Error::Conflict(detail)) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/conflict".to_string(),
                title: "Conflict".to_string(),
                status: Some(StatusCode::CONFLICT.as_u16()),
                detail: detail.clone(),
                errors: Default::default(),
            },
            // Session-Handles.md SH-AREQ5: the name a launch asked for is held
            // by a live session of its scope; the detail names that session.
            ServerError::Database(err @ ah_local_db::Error::SessionNameHeld { .. }) => {
                ProblemDetails {
                    problem_type: "https://docs.example.com/errors/session-name-held".to_string(),
                    title: "Session Name Held".to_string(),
                    status: Some(StatusCode::CONFLICT.as_u16()),
                    detail: err.to_string(),
                    errors: Default::default(),
                }
            }
            // FSA12: a member transaction re-checks membership; a revoked or
            // suspended one is the caller's lack of access, not a failure.
            ServerError::Database(err @ ah_local_db::Error::MembershipInactive) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/forbidden".to_string(),
                title: "Forbidden".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: err.to_string(),
                errors: Default::default(),
            },
            ServerError::Database(err) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/database".to_string(),
                title: "Database Error".to_string(),
                status: Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16()),
                detail: format!("Database operation failed: {}", err),
                errors: Default::default(),
            },
            ServerError::Auth(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/auth".to_string(),
                title: "Authentication Failed".to_string(),
                status: Some(StatusCode::UNAUTHORIZED.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::Authorization(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/authz".to_string(),
                title: "Authorization Failed".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::Validation(_err) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/validation".to_string(),
                title: "Validation Error".to_string(),
                status: Some(StatusCode::BAD_REQUEST.as_u16()),
                detail: "Request validation failed".to_string(),
                errors: Default::default(), // TODO: Properly handle validation errors
            },
            ServerError::SessionNotFound(id) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-found".to_string(),
                title: "Session Not Found".to_string(),
                status: Some(StatusCode::NOT_FOUND.as_u16()),
                detail: format!("Session with ID '{}' not found", id),
                errors: Default::default(),
            },
            ServerError::TaskNotFound(id) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-found".to_string(),
                title: "Task Not Found".to_string(),
                status: Some(StatusCode::NOT_FOUND.as_u16()),
                detail: format!("Task with ID '{}' not found", id),
                errors: Default::default(),
            },
            ServerError::FeedbackNotFound(id) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-found".to_string(),
                title: "Feedback Request Not Found".to_string(),
                status: Some(StatusCode::NOT_FOUND.as_u16()),
                detail: format!("Feedback request with ID '{}' not found", id),
                errors: Default::default(),
            },
            ServerError::LoginNotFound(id) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-found".to_string(),
                title: "Login Request Not Found".to_string(),
                status: Some(StatusCode::NOT_FOUND.as_u16()),
                detail: format!("Login request with ID '{}' not found", id),
                errors: Default::default(),
            },
            ServerError::BadRequest(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/bad-request".to_string(),
                title: "Bad Request".to_string(),
                status: Some(StatusCode::BAD_REQUEST.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::UsageItemInvalid { .. } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/bad-request".to_string(),
                title: "Bad Request".to_string(),
                status: Some(StatusCode::BAD_REQUEST.as_u16()),
                detail: self.to_string(),
                errors: Default::default(),
            },
            ServerError::Forbidden(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/forbidden".to_string(),
                title: "Forbidden".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::CapabilityDenied(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/capability-denied".to_string(),
                title: "Capability Denied".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::ConnectorCapabilityDenied {
                detail,
                capability,
                key,
                policy_revision,
            } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/capability-denied".to_string(),
                title: "Capability Denied".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: detail.clone(),
                errors: std::collections::HashMap::from([
                    (
                        ah_rest_api_contract::DENIED_CAPABILITY_MEMBER.to_string(),
                        vec![capability.clone()],
                    ),
                    (
                        ah_rest_api_contract::DENIED_KEY_MEMBER.to_string(),
                        vec![key.clone()],
                    ),
                    (
                        ah_rest_api_contract::POLICY_REVISION_MEMBER.to_string(),
                        vec![policy_revision.to_string()],
                    ),
                ]),
            },
            ServerError::NotFound(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-found".to_string(),
                title: "Not Found".to_string(),
                status: Some(StatusCode::NOT_FOUND.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::UnprocessableEntity(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/unprocessable-entity".to_string(),
                title: "Unprocessable Entity".to_string(),
                status: Some(StatusCode::UNPROCESSABLE_ENTITY.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::Conflict(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/conflict".to_string(),
                title: "Conflict".to_string(),
                status: Some(StatusCode::CONFLICT.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::StructuredPromptUnavailable(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/structured-prompt-unavailable"
                    .to_string(),
                title: "Structured Prompt Unavailable".to_string(),
                status: Some(StatusCode::CONFLICT.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::Gone(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/gone".to_string(),
                title: "Gone".to_string(),
                status: Some(StatusCode::GONE.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::PreconditionFailed(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/precondition-failed".to_string(),
                title: "Precondition Failed".to_string(),
                status: Some(StatusCode::PRECONDITION_FAILED.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::PreconditionFailedWithDetails {
                detail,
                current_head,
                current_head_content,
                expected_head,
            } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/precondition-failed".to_string(),
                title: "Precondition Failed".to_string(),
                status: Some(StatusCode::PRECONDITION_FAILED.as_u16()),
                detail: detail.clone(),
                errors: std::collections::HashMap::from([
                    ("currentHead".to_string(), vec![current_head.clone()]),
                    (
                        "currentHeadContentId".to_string(),
                        vec![current_head_content.clone()],
                    ),
                    ("expectedHead".to_string(), vec![expected_head.clone()]),
                ]),
            },
            ServerError::UnsupportedMediaType(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/unsupported-media-type".to_string(),
                title: "Unsupported Media Type".to_string(),
                status: Some(StatusCode::UNSUPPORTED_MEDIA_TYPE.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::PayloadTooLarge(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/payload-too-large".to_string(),
                title: "Payload Too Large".to_string(),
                status: Some(StatusCode::PAYLOAD_TOO_LARGE.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::DataAuthRequired(reason) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/data-auth-required".to_string(),
                title: "Data Endpoint Authentication Required".to_string(),
                status: Some(StatusCode::UNAUTHORIZED.as_u16()),
                detail: reason.clone(),
                errors: Default::default(),
            },
            ServerError::DataSourceNotGranted(reason) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/data-source-not-granted".to_string(),
                title: "Data Source Not Granted".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: reason.clone(),
                errors: Default::default(),
            },
            ServerError::DisjointDataSourcePolicy(reason) => ProblemDetails {
                problem_type: format!(
                    "https://docs.example.com/errors/{}",
                    ah_domain_types::DISJOINT_DATA_SOURCE_POLICY_CODE
                ),
                title: "Disjoint Data-Source Policy".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: reason.clone(),
                errors: Default::default(),
            },
            ServerError::StepUpRequired { reason, methods } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/step-up-required".to_string(),
                title: "Step-Up Required".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: reason.clone(),
                errors: std::collections::HashMap::from([(
                    "stepUpMethods".to_string(),
                    methods.clone(),
                )]),
            },
            ServerError::ReadBudgetExhausted {
                reason,
                retry_after_secs,
            } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/read-budget-exhausted".to_string(),
                title: "Read Budget Exhausted".to_string(),
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                detail: reason.clone(),
                errors: retry_after_secs
                    .map(|secs| {
                        std::collections::HashMap::from([(
                            "retryAfterSeconds".to_string(),
                            vec![secs.to_string()],
                        )])
                    })
                    .unwrap_or_default(),
            },
            ServerError::StepUpFailed(reason) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/step-up-failed".to_string(),
                title: "Step-Up Failed".to_string(),
                status: Some(StatusCode::FORBIDDEN.as_u16()),
                detail: reason.clone(),
                errors: Default::default(),
            },
            ServerError::StepUpLockedOut { retry_after_secs } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/step-up-locked-out".to_string(),
                title: "Step-Up Locked Out".to_string(),
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                detail: format!(
                    "too many step-up attempts failed; try again in {retry_after_secs} seconds"
                ),
                errors: std::collections::HashMap::from([(
                    "retryAfterSeconds".to_string(),
                    vec![retry_after_secs.to_string()],
                )]),
            },
            ServerError::HistoryUnavailable(reason) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/history-unavailable".to_string(),
                title: "History Unavailable".to_string(),
                status: Some(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                detail: reason.clone(),
                errors: Default::default(),
            },
            ServerError::ServiceUnavailable(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/service-unavailable".to_string(),
                title: "Service Unavailable".to_string(),
                status: Some(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            ServerError::SessionInspectionIncomplete(message) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/session-inspection-incomplete"
                    .to_string(),
                title: "Session inspection incomplete".to_string(),
                status: Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16()),
                detail: message.clone(),
                errors: Default::default(),
            },
            ServerError::UsageStoreBusy { saturated, .. } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/usage-store-busy".to_string(),
                title: if *saturated {
                    "Too Many Requests"
                } else {
                    "Service Unavailable"
                }
                .to_string(),
                status: Some(if *saturated {
                    StatusCode::TOO_MANY_REQUESTS.as_u16()
                } else {
                    StatusCode::SERVICE_UNAVAILABLE.as_u16()
                }),
                detail: self.to_string(),
                errors: Default::default(),
            },
            ServerError::SessionMessageBound { .. } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/too-many-requests".to_string(),
                title: "Too Many Requests".to_string(),
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                detail: self.to_string(),
                errors: Default::default(),
            },
            ServerError::InspectionInProgress { .. } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/inspection-in-progress".to_string(),
                title: "Inspection In Progress".to_string(),
                status: Some(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                detail: INSPECTION_IN_PROGRESS_DETAIL.to_string(),
                errors: Default::default(),
            },
            ServerError::Internal(_msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/internal".to_string(),
                title: "Internal Server Error".to_string(),
                status: Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16()),
                detail: "Internal server error".to_string(),
                errors: Default::default(),
            },
            ServerError::VaultLocked(detail) => ProblemDetails {
                problem_type: VAULT_LOCKED_PROBLEM_TYPE.to_string(),
                title: "Vault locked".to_string(),
                status: Some(StatusCode::LOCKED.as_u16()),
                detail: detail.clone(),
                errors: Default::default(),
            },
            ServerError::RateLimited => ProblemDetails {
                problem_type: "https://docs.example.com/errors/rate-limited".to_string(),
                title: "Rate Limited".to_string(),
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                detail: "Too many requests".to_string(),
                errors: Default::default(),
            },
            ServerError::TooManyRequests(msg) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/too-many-requests".to_string(),
                title: "Too Many Requests".to_string(),
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                detail: msg.clone(),
                errors: Default::default(),
            },
            // The real body is rendered by `IntoResponse` below, which carries
            // the numbers. This keeps the status correct for any caller that
            // renders a problem document instead.
            ServerError::BudgetExhausted(refusal) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/budget-exhausted".to_string(),
                title: "Budget Exhausted".to_string(),
                status: Some(StatusCode::TOO_MANY_REQUESTS.as_u16()),
                detail: refusal.detail.clone(),
                errors: Default::default(),
            },
            ServerError::NotImplemented(feature) => ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-implemented".to_string(),
                title: "Not Implemented".to_string(),
                status: Some(StatusCode::NOT_IMPLEMENTED.as_u16()),
                detail: format!("Feature '{}' is not yet implemented", feature),
                errors: Default::default(),
            },
            ServerError::FleetRequirementsUnmet(fleet_err) => {
                // Format the unmet requirements as a human-readable message
                let mut detail_parts = Vec::new();
                for unmet in &fleet_err.unmet {
                    detail_parts.push(format!("{}: {}", unmet.requirement, unmet.reason));
                }
                if !fleet_err.unavailable_hosts.is_empty() {
                    detail_parts.push(format!(
                        "Unavailable hosts: {}",
                        fleet_err.unavailable_hosts.join(", ")
                    ));
                }
                let detail = if detail_parts.is_empty() {
                    "Fleet requirements cannot be satisfied".to_string()
                } else {
                    detail_parts.join("; ")
                };

                ProblemDetails {
                    problem_type: "https://docs.example.com/errors/fleet-requirements-unmet"
                        .to_string(),
                    title: "Fleet Requirements Unmet".to_string(),
                    status: Some(StatusCode::CONFLICT.as_u16()),
                    detail,
                    errors: Default::default(),
                }
            }
            // The real body (with the code's own fields) is rendered by
            // `IntoResponse` below.
            ServerError::ContextBreakdown(error) => ProblemDetails {
                problem_type: format!(
                    "https://docs.example.com/errors/context-breakdown-{}",
                    error.code.as_str().replace('_', "-")
                ),
                title: "Context Breakdown Unavailable".to_string(),
                status: Some(error.code.status()),
                detail: error.detail.clone(),
                errors: Default::default(),
            },
            // The real body is rendered by `IntoResponse` below.
            ServerError::ExecutorUnavailable { detail, .. } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/executor-unavailable".to_string(),
                title: "Executor Unavailable".to_string(),
                status: Some(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                detail: detail.clone(),
                errors: Default::default(),
            },
            // The real body is rendered by `IntoResponse` below, which carries
            // the diagnostics as data.
            ServerError::AdmissionRefused { diagnostics } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/admission-refused".to_string(),
                title: "Launch Not Admitted".to_string(),
                status: Some(StatusCode::UNPROCESSABLE_ENTITY.as_u16()),
                detail: crate::admission::describe(diagnostics),
                errors: Default::default(),
            },
            ServerError::ExecutorPlacementRefused {
                detail,
                connected_executors,
                unmet,
            } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/no-matching-executor".to_string(),
                title: "No Matching Executor".to_string(),
                status: Some(StatusCode::CONFLICT.as_u16()),
                detail: detail.clone(),
                errors: [
                    ("connectedExecutors", connected_executors),
                    ("unmet", unmet),
                ]
                .into_iter()
                .filter(|(_, values)| !values.is_empty())
                .map(|(key, values)| (key.to_string(), values.clone()))
                .collect(),
            },
            ServerError::UpstreamRefused {
                server,
                status,
                problem,
            } => ProblemDetails {
                problem_type: problem.problem_type.clone(),
                title: problem.title.clone(),
                // A status outside the error range is not relayed as-is: the
                // daemon's request failed whatever the server sent.
                status: Some(if (400..=599).contains(status) {
                    *status
                } else {
                    StatusCode::BAD_GATEWAY.as_u16()
                }),
                detail: format!("{server}: {}", problem.detail),
                errors: problem.errors.clone(),
            },
            // The real body is rendered by `IntoResponse` below.
            ServerError::SpendApproval { status, body } => ProblemDetails {
                problem_type: format!("https://docs.example.com/errors/{}", body.error),
                title: "Budget Approval Refused".to_string(),
                status: Some(status.as_u16()),
                detail: body.detail.clone(),
                errors: Default::default(),
            },
            // The real body is rendered by `IntoResponse` below, which carries
            // the refusal's code as data.
            ServerError::ManagedHostRefused { code, detail } => ProblemDetails {
                problem_type: format!("https://docs.example.com/errors/{code}"),
                title: "Managed Executor Refused".to_string(),
                status: Some(StatusCode::CONFLICT.as_u16()),
                detail: detail.clone(),
                errors: Default::default(),
            },
            // The real body is rendered by `IntoResponse` below, which carries
            // the unmet list as data rather than as prose.
            ServerError::NoMatchingExecutor { unmet } => ProblemDetails {
                problem_type: "https://docs.example.com/errors/no-matching-executor".to_string(),
                title: "No Matching Executor".to_string(),
                status: Some(StatusCode::CONFLICT.as_u16()),
                detail: format!(
                    "no executor in this task's fleet satisfies the required features: {}",
                    unmet
                        .iter()
                        .map(|reason| format!("{} ({})", reason.name.as_str(), reason.reason))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
                errors: Default::default(),
            },
        }
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        if let ServerError::Internal(detail) = &self {
            tracing::error!(
                error = %detail,
                "internal server error suppressed from client response"
            );
        }
        // A budget refusal answers with its OWN body, not a problem document:
        // the spec's `429` carries `{remaining, required}` as numbers so a
        // Manager can decide whether to split the work or ask the user, and
        // `ProblemDetails.errors` is a map of strings.
        if let ServerError::BudgetExhausted(refusal) = &self {
            return (StatusCode::TOO_MANY_REQUESTS, Json(refusal.clone())).into_response();
        }
        // Likewise a placement refusal: `unmet` is a LIST OF FEATURES, and a
        // problem document could only carry it as flattened strings. A Manager
        // has to be able to read the feature name back out to decide whether to
        // drop the node, ask the user to enrol a host, or route the work
        // elsewhere.
        if let ServerError::SpendApproval { status, body } = &self {
            return (*status, Json(body.as_ref().clone())).into_response();
        }
        if let ServerError::ManagedHostRefused { code, detail } = &self {
            return (
                StatusCode::CONFLICT,
                Json(ManagedHostRefusedBody {
                    error: (*code).to_string(),
                    detail: detail.clone(),
                }),
            )
                .into_response();
        }
        if let ServerError::NoMatchingExecutor { unmet } = &self {
            return (
                StatusCode::CONFLICT,
                Json(NoMatchingExecutorBody {
                    error: "no_matching_executor",
                    unmet: unmet.clone(),
                }),
            )
                .into_response();
        }
        if let ServerError::AdmissionRefused { diagnostics } = &self {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(AdmissionRefusedBody {
                    error: "admission_refused".to_string(),
                    detail: crate::admission::describe(diagnostics),
                    diagnostics: diagnostics.clone(),
                }),
            )
                .into_response();
        }
        if let ServerError::ExecutorUnavailable {
            executor_id,
            detail,
        } = &self
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ExecutorUnavailableBody {
                    code: "executor_unavailable".to_string(),
                    executor: executor_id.clone(),
                    detail: detail.clone(),
                }),
            )
                .into_response();
        }
        // A context-breakdown error: the problem document plus the code and the
        // code's own fields (RFC 9457 extension members), and `Retry-After` for
        // a `429`.
        if let ServerError::ContextBreakdown(error) = &self {
            let mut body =
                serde_json::to_value(self.to_problem()).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(fields) = body.as_object_mut() {
                fields.insert("code".to_string(), error.code.as_str().into());
                if let Some(reason) = error.reason {
                    fields.insert("reason".to_string(), reason.as_str().into());
                }
                if let Some(latest) = &error.latest_request_id {
                    fields.insert("latestRequestId".to_string(), latest.clone().into());
                }
                if let Some(secs) = error.retry_after_secs {
                    fields.insert("retryAfterSeconds".to_string(), secs.into());
                }
            }
            let status = StatusCode::from_u16(error.code.status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut response = (status, Json(body)).into_response();
            if let Some(secs) = error.retry_after_secs {
                response.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from(secs),
                );
            }
            return response;
        }
        // A capture still running is retryable, and says so twice: in the
        // standard `Retry-After` header for HTTP clients, and in the body
        // (RFC 9457 extension members) because a server relaying the answer
        // for a direct session carries the body, not the origin's headers.
        // A malformed usage item: the stable code and the item's index, as
        // RFC 9457 extension members, which the remote proxy reads to split
        // the batch and log why.
        if let ServerError::UsageItemInvalid { index, .. } = &self {
            let mut body =
                serde_json::to_value(self.to_problem()).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(fields) = body.as_object_mut() {
                fields.insert("code".to_string(), "llm_usage_item_invalid".into());
                fields.insert("itemIndex".to_string(), (*index).into());
            }
            return (StatusCode::BAD_REQUEST, Json(body)).into_response();
        }
        if let ServerError::UsageStoreBusy {
            saturated,
            retry_after_secs,
        } = &self
        {
            let mut body =
                serde_json::to_value(self.to_problem()).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(fields) = body.as_object_mut() {
                fields.insert("retryAfterSeconds".to_string(), (*retry_after_secs).into());
            }
            let status = if *saturated {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            return (
                status,
                [(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from(*retry_after_secs),
                )],
                Json(body),
            )
                .into_response();
        }
        if let ServerError::SessionMessageBound { retry_after_secs } = &self {
            let mut body =
                serde_json::to_value(self.to_problem()).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(fields) = body.as_object_mut() {
                fields.insert("code".to_string(), "session_message_bound".into());
                fields.insert("retryAfterSeconds".to_string(), (*retry_after_secs).into());
            }
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from(*retry_after_secs),
                )],
                Json(body),
            )
                .into_response();
        }
        // The vault-locked refusal: the problem document with the stable
        // code as an RFC 9457 extension member, served as
        // `application/problem+json` (https://www.rfc-editor.org/rfc/rfc9457).
        if let ServerError::VaultLocked(_) = &self {
            let mut body =
                serde_json::to_value(self.to_problem()).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(fields) = body.as_object_mut() {
                fields.insert("code".to_string(), VAULT_LOCKED_CODE.into());
            }
            return (
                StatusCode::LOCKED,
                [(
                    axum::http::header::CONTENT_TYPE,
                    axum::http::HeaderValue::from_static("application/problem+json"),
                )],
                Json(body),
            )
                .into_response();
        }
        if let ServerError::InspectionInProgress { retry_after_secs } = &self {
            let mut body =
                serde_json::to_value(self.to_problem()).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(fields) = body.as_object_mut() {
                fields.insert("code".to_string(), "inspection_in_progress".into());
                fields.insert("retryAfterSeconds".to_string(), (*retry_after_secs).into());
            }
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from(*retry_after_secs),
                )],
                Json(body),
            )
                .into_response();
        }
        let problem = self.to_problem();
        let status = StatusCode::from_u16(problem.status.unwrap_or(500))
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(problem)).into_response()
    }
}

/// The problem type of [`ServerError::VaultLocked`], as
/// `specs/REST-Service/API.md` § "Create Task / Session: a one-off provider
/// key" gives it.
pub const VAULT_LOCKED_PROBLEM_TYPE: &str = "https://docs.agent-harbor.com/errors/vault-locked";
/// The stable code of [`ServerError::VaultLocked`].
pub const VAULT_LOCKED_CODE: &str = "vault-locked";

impl From<crate::session_credentials::VaultLocked> for ServerError {
    fn from(refusal: crate::session_credentials::VaultLocked) -> Self {
        ServerError::VaultLocked(refusal.to_string())
    }
}

/// Convert any error to ServerError
impl From<anyhow::Error> for ServerError {
    fn from(err: anyhow::Error) -> Self {
        ServerError::Internal(err.to_string())
    }
}

/// Convert validation errors
impl From<validator::ValidationError> for ServerError {
    fn from(err: validator::ValidationError) -> Self {
        ServerError::BadRequest(err.to_string())
    }
}

/// Convert IO errors
impl From<std::io::Error> for ServerError {
    fn from(err: std::io::Error) -> Self {
        ServerError::Internal(format!("IO error: {}", err))
    }
}

impl From<tungstenite::Error> for ServerError {
    fn from(err: tungstenite::Error) -> Self {
        ServerError::Internal(format!("WebSocket error: {}", err))
    }
}

/// Convert ACP errors into server errors for unified handling
impl From<crate::acp::AcpError> for ServerError {
    fn from(err: crate::acp::AcpError) -> Self {
        match err {
            crate::acp::AcpError::Disabled => {
                ServerError::NotImplemented("ACP gateway is disabled in configuration".to_string())
            }
            crate::acp::AcpError::Transport(io_err) => {
                ServerError::Internal(format!("ACP transport error: {}", io_err))
            }
            crate::acp::AcpError::Internal(msg) => ServerError::Internal(msg),
            refusal @ crate::acp::AcpError::LoginRequired { .. } => {
                ServerError::Internal(refusal.to_string())
            }
        }
    }
}

/// Convert onboarding config errors into server errors
impl From<ah_core::onboard::config::OnboardConfigError> for ServerError {
    fn from(err: ah_core::onboard::config::OnboardConfigError) -> Self {
        ServerError::Internal(format!("Onboarding configuration error: {}", err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The budget refusal is boxed, so its size does not set `ServerError`'s,
    /// which every handler's `ServerResult` temporaries carry (see
    /// [`ServerError::BudgetExhausted`]). Unboxing it fails this test.
    #[test]
    fn the_budget_refusal_does_not_set_the_size_of_server_error() {
        let error = std::mem::size_of::<ServerError>();
        let refusal = std::mem::size_of::<crate::budget::BudgetRefusal>();
        assert!(
            error < refusal,
            "ServerError ({error} bytes) is not smaller than the BudgetRefusal ({refusal} bytes)"
        );
    }

    /// `503`, `Retry-After`, and a problem document carrying the stable code
    /// and the retry delay a relaying server needs without the header.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn inspection_in_progress_is_a_retryable_503() {
        let response = ServerError::InspectionInProgress {
            retry_after_secs: 5,
        }
        .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get(axum::http::header::RETRY_AFTER).unwrap(),
            "5"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "inspection_in_progress");
        assert_eq!(body["retryAfterSeconds"], 5);
        assert_eq!(body["status"], 503);
        assert_eq!(body["detail"], INSPECTION_IN_PROGRESS_DETAIL);
        assert_eq!(
            body["type"],
            "https://docs.example.com/errors/inspection-in-progress"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn internal_errors_do_not_expose_diagnostic_detail_to_clients() {
        let upstream = "POST https://gitlab.internal/oauth/token: connection refused";
        let problem = ServerError::Internal(upstream.to_string()).to_problem();

        assert_eq!(problem.title, "Internal Server Error");
        assert_eq!(
            problem.status,
            Some(StatusCode::INTERNAL_SERVER_ERROR.as_u16())
        );
        assert_eq!(problem.detail, "Internal server error");
        assert!(
            !problem.detail.contains("gitlab.internal"),
            "internal upstream host leaked through ProblemDetails.detail"
        );
        assert!(
            !problem.detail.contains("connection refused"),
            "internal transport error leaked through ProblemDetails.detail"
        );
    }
}
