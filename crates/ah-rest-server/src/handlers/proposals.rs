// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Write-gated tool proposals: the Connector Tool Gateway's server half and the
//! approval endpoints (`specs/Department-SaaS-Connectors.md` §"Read-Only Default
//! vs. Write-Gated Tool Policies", milestone M3).
//!
//! - `POST /api/v1/proposals` holds a write-gated call
//!   ([`ah_extensions::proposal::hold_write_gated_call`]) for a live session
//!   this server knows, in the workspace it recorded for that session (the
//!   caller names no workspace; `session_workspace`): it re-evaluates the
//!   connector's `[connector_policy]` itself (the request only names the
//!   connector and the tool), refuses the call when the capability policy
//!   denies it (`403` `capability-denied`,
//!   [`refuse_a_denied_call`]), writes the Markdown artifact, records the proposal
//!   in the server's database ([`crate::proposal_store`]), and publishes a
//!   `DraftApproval` notification to the escalation chain. The external API is
//!   not called.
//! - `GET /api/v1/proposals` and `GET /api/v1/proposals/{id}` read the
//!   proposal store.
//! - `POST /api/v1/proposals/{id}/approve` and `…/reject` decide it. Approval
//!   is authorized against the org context
//!   ([`ah_extensions::proposal::authorize_decision`]) and then performs the held
//!   call **once**, through the shared operation executor's integration-effect
//!   path ([`crate::operation_effects`], `specs/Graph-Workflows.md` GW2): the
//!   effect is sent to the integration action the operator registered under the
//!   tool's name, with the proposal id as its idempotency key, and recovered
//!   after a lost answer only as the registration allows. Every transition
//!   (the decision, each execution claim, each outcome) is a compare-and-swap
//!   in the proposal store, and every claim and outcome is in its effect log.
//!   The receipt is then appended to the proposal artifact.
//! - The capability policy is consulted again twice on the way
//!   ([`current_denial`], the check `POST /api/v1/proposals` runs): before a
//!   person's approval of a pending proposal takes effect (a `denied` call is
//!   rejected by the policy instead, APR-AREQ10), and after the approval has
//!   claimed the call, just before the executor sends it (a `denied` call is
//!   not sent; the proposal is rejected by the policy too, unless an earlier
//!   attempt may have sent it, which then stays `ambiguous`). A rejection is
//!   never checked: a person may always reject.
//!
//! # Where the call runs
//!
//! The action is looked up by **tool name** in `[operations.integration-actions]`
//! (`"stripe.refunds.create"`), so a proposal can only reach an endpoint the
//! operator registered for that tool; a payload cannot choose its target or its
//! credential (the executor's own rule). The request body is the MCP
//! JSON-RPC `tools/call` of the held call, so a registration pointing at a
//! connector's streamable-HTTP MCP endpoint is all the wiring a connector
//! needs. Like integration operations, this runs only on a single-operator
//! server: the registry holds the operator's credentials
//! (`crate::handlers::operations::performs_integrations`).
//!
//! With no action registered for the tool, the call runs against the
//! connector's own stdio MCP server (Department SaaS Connectors M7e, operator
//! decision I; [`perform_stdio`]): the command this server's own Extension
//! store declares for the connector ([`stdio_target`], never one from the
//! request or the workspace), started for each attempt by this server's `ah`
//! (`ah extensions connector-call`) in a new sandbox with the requesting
//! session's sandbox profile, its executor credentials (never the session's)
//! only through a broker started for the call, and `initialize` plus one
//! `tools/call` with the proposal id as idempotency key
//! ([`operation_effects::call_stdio_connector`]).
//!
//! # Who may decide
//!
//! The authenticated principal is mapped to an org person through the merged
//! org configuration of the proposal's workspace (`ah_user_ids`); a person in
//! the category's escalation chain or holding its grant may decide, and
//! approving a spend needs an envelope that covers it. An unauthenticated caller
//! on the single-user default tenant is the local owner, as for session sharing
//! (`crate::grantee_resolver`), **but only when it presents the approver
//! credential** ([`APPROVER_HEADER`]): the write gate exists to stop the
//! requesting agent from performing the effect itself, and the agent reaches
//! this API unauthenticated, so deciding as the local owner needs a secret in the
//! sandbox-hidden connector proposal directory that the agent does not hold.
//! On a single-user server the person's UI credentials are further proofs
//! (operator decision Q; [`crate::data_auth::proposal_decision_ui_credential`]):
//! the GUI token, which the daemon mints only for an unsandboxed peer, and the
//! signed-in WebUI's `ah_ui_session` cookie from the WebUI's own page (the
//! SDS5 CSRF rule), which no sandbox can read because the Linux sandbox hides
//! the browsers' profile directories. The decision records which proof was
//! presented (`credential`). An
//! approval over the caller's envelope is refused (`403`) and escalated: the
//! next chain level that covers the amount is notified and the attempt is
//! recorded on the proposal.

use std::path::{Path as FsPath, PathBuf};

use ah_extensions::approved_call::{self, ApprovedCallPlan, ApprovedCallSandbox};
use ah_extensions::builtin::InstalledWithBuiltins;
use ah_extensions::capability::{
    ConnectorToolDecision, evaluate_connector_tool, select_capability,
};
use ah_extensions::proposal::{
    self, Approver, ApproverCredentialDir, CredentialDirError, DecisionError, DraftApprovalNotice,
    ExecutionClaimError, ExecutionReceipt, ExecutionState, HoldContext, HoldRequest,
    NoticeRecipient, ProposalError, ProposalRecord, Verdict, artifact,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_org_context::OrgContext;
use ah_rest_api_contract::{
    CreateProposalRequest, CreateProposalResponse, DecideProposalRequest, Proposal,
    ProposalDecisionInfo, ProposalEscalation, ProposalExecution, ProposalExecutionReceipt,
    ProposalListResponse, ProposalRoutedLevel, ProposalRouting, ProposalStatus,
};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Json;
use chrono::Utc;
use serde_json::{Value, json};

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::data_auth::ProposalDecisionUiCredential;
use crate::error::ServerError;
use crate::middleware::tenant::RequestPrincipal;
use crate::operation_effects::{self, LookupOutcome, SendOutcome, StdioCallOutcome};
use crate::operation_registry::RegisteredIntegrationAction;
use crate::proposal_store::{ProposalStore, ProposalStoreError};
use crate::state::AppState;

/// How many sends a proposal's effect may take under one idempotency key
/// (GW2's bound for recovering an ambiguous effect).
const MAX_SEND_ATTEMPTS: u32 = 3;

/// The subject recorded for an unauthenticated caller on the single-user
/// default tenant.
const LOCAL_OWNER_SUBJECT: &str = "owner";

/// The request header carrying the approver credential of the local owner.
pub const APPROVER_HEADER: &str = "x-ah-proposal-approver";

/// The file, in the connector proposal directory, holding the approver
/// credential.
pub use ah_extensions::proposal::credential::APPROVER_TOKEN_FILE;

/// The connector proposal directory of a daemon whose database is
/// `daemon_db_path`: the directory beside it, holding the approver credential,
/// that every sandbox hides (`ah_domain_types::agent_harbor_state`).
pub fn proposal_dir_beside(daemon_db_path: &FsPath) -> PathBuf {
    daemon_db_path.with_file_name("connector-proposals")
}

/// Where the connector proposal directory lives when nothing configures it:
/// beside the daemon database, as the daemon itself places it, else under the
/// Agent Harbor home.
pub fn default_proposal_dir() -> Option<PathBuf> {
    ah_local_db::Database::default_daemon_path()
        .ok()
        .map(|db| proposal_dir_beside(&db))
        .or_else(|| ah_core::ah_base_config_dir().map(|dir| dir.join("connector-proposals")))
}

/// Create the connector proposal directory at `dir` and the approver
/// credential in it, owner-only, when either is missing.
///
/// The directory's owner calls this **before any sandboxed session can
/// start**: the daemon at startup (and every server whose configuration names
/// the directory, when it is built), and every launcher before it builds any
/// sandbox, with or without a connector (`ah_cli::sandbox::create_sandbox`;
/// also a launch that puts a connector behind the gateway). A sandbox hides
/// only the state paths that exist when it starts, so a directory first
/// created by a request (which the requesting agent itself can make) would be
/// visible to that agent together with the credential in it. Request handling
/// therefore never creates either ([`ApproverCredentialDir::open`],
/// [`read_approver_token`]).
pub fn initialize_approver_credential(dir: &FsPath) -> Result<(), CredentialDirError> {
    ApproverCredentialDir::initialize(dir).map(|_| ())
}

/// [`initialize_approver_credential`] for a server whose configuration names
/// the connector proposal directory (and that is not multi-tenant, where
/// proposals do not exist). Called when the server is built, before it serves
/// a request; a failure is logged, and proposal requests then fail closed on
/// the missing directory.
pub fn initialize_configured_approver_credential(config: &crate::config::ServerConfig) {
    if config.deployment_mode == DeploymentMode::MultiTenant {
        return;
    }
    let Some(dir) = &config.connector_proposals_dir else {
        return;
    };
    if let Err(error) = initialize_approver_credential(dir) {
        tracing::error!(
            %error,
            "the connector proposal directory could not be initialized; connector proposals are \
             unavailable until it is fixed"
        );
    }
}

/// The approver credential in the connector proposal directory `dir`, if its
/// owner created one. Only reads: a missing directory or credential is
/// `None`, never created. This is what `ah proposals approve|reject` presents
/// to this machine's daemon.
pub fn read_approver_token(dir: &FsPath) -> Result<Option<String>, CredentialDirError> {
    ApproverCredentialDir::open(dir)?.approver_token()
}

/// Compare two secrets without stopping at the first differing byte.
fn secrets_equal(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// Whether `headers` carry the approver credential in `directory`. Only reads
/// the credential: a request never creates it
/// ([`initialize_approver_credential`] does, before any session exists), so
/// with none on disk nothing a caller presents matches.
fn presents_approver_token(headers: &HeaderMap, directory: &ApproverCredentialDir) -> bool {
    let Some(presented) = headers.get(APPROVER_HEADER).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    match directory.approver_token() {
        Ok(Some(expected)) => secrets_equal(presented.trim().as_bytes(), expected.as_bytes()),
        Ok(None) => {
            tracing::warn!(
                directory = %directory.dir().display(),
                "the proposal approver credential does not exist (the daemon creates it at \
                 startup); a decision without signing in is refused"
            );
            false
        }
        Err(err) => {
            tracing::warn!(error = %err, "the proposal approver credential is unavailable");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Plumbing
// ---------------------------------------------------------------------------

/// Proposals are a single-operator feature: the integration actions they run
/// are the operator's own, with the operator's credentials
/// ([`crate::handlers::operations`]).
fn ensure_supported(state: &AppState) -> ServerResult<()> {
    if state.config.deployment_mode == DeploymentMode::MultiTenant {
        return Err(ServerError::NotFound(
            "connector proposals are not available on a multi-tenant server: the integration \
             actions they run are the operator's own"
                .to_string(),
        ));
    }
    Ok(())
}

/// The connector proposal directory: the configured one, else
/// `connector-proposals/` beside the daemon database or under the Agent
/// Harbor home.
fn proposal_dir(state: &AppState) -> ServerResult<PathBuf> {
    state
        .config
        .connector_proposals_dir
        .clone()
        .or_else(default_proposal_dir)
        .ok_or_else(|| {
            ServerError::Internal(
                "no directory is configured for the connector proposal approver credential and \
                 the Agent Harbor home cannot be resolved"
                    .to_string(),
            )
        })
}

/// The connector proposal directory, which its owner must have initialized:
/// a request never creates it, so a missing or unsafe one fails closed.
fn open_credential_dir(state: &AppState) -> ServerResult<ApproverCredentialDir> {
    ApproverCredentialDir::open(proposal_dir(state)?)
        .map_err(|error| ServerError::Internal(error.to_string()))
}

/// Whether `headers` carry this server's local approver credential: the
/// request comes from the local owner's own tools outside a sandbox, not from
/// an agent (module docs of `ah_extensions::proposal::credential`). A spend
/// approval by the unauthenticated local owner is told apart from an agent's
/// the same way (`crate::budget_approval`). `false` when the header is absent
/// or the directory cannot be opened.
pub(crate) async fn request_presents_local_approver(state: &AppState, headers: &HeaderMap) -> bool {
    if !headers.contains_key(APPROVER_HEADER) {
        return false;
    }
    let Ok(directory) = open_credential_dir(state) else {
        return false;
    };
    let headers = headers.clone();
    blocking(move || presents_approver_token(&headers, &directory))
        .await
        .unwrap_or(false)
}

/// The proposals of the caller's organization.
fn proposal_store(state: &AppState, tenant: &TenantContext) -> ProposalStore {
    ProposalStore::new(&state.db, tenant.org_id().as_str())
}

fn store_error(error: ProposalStoreError) -> ServerError {
    match error {
        ProposalStoreError::InvalidId(id) => {
            ServerError::BadRequest(format!("'{id}' is not a proposal id"))
        }
        ProposalStoreError::NotFound(id) => ServerError::NotFound(format!("proposal {id}")),
        ProposalStoreError::Exists(id) => {
            ServerError::Conflict(format!("proposal {id} already exists"))
        }
        other => ServerError::Internal(other.to_string()),
    }
}

/// Run blocking filesystem work off the async runtime.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> ServerResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| ServerError::Internal(format!("proposal task failed: {err}")))
}

/// The workspace's org context. No `[org]` sections is a solo workspace
/// ([`ah_org_context::solo`]); a malformed configuration is an error the caller
/// refuses on (fail closed), never an unrestricted context.
async fn org_context(
    state: &AppState,
    tenant: &TenantContext,
    workspace_root: &FsPath,
) -> ServerResult<OrgContext> {
    match crate::config::resolve_session_org_context(
        &state.db,
        tenant.org_id().as_str(),
        Some(workspace_root),
    )
    .await
    {
        Ok(Some(org)) => Ok(org),
        Ok(None) => Ok(ah_org_context::solo()),
        // The reason stays in the server log: the configuration is the
        // workspace owner's, and the caller (on `POST /api/v1/proposals`, the
        // requesting agent) is told only that it was refused.
        Err(err) => {
            tracing::warn!(
                workspace = %workspace_root.display(),
                error = %err,
                "the organization context of a proposal's workspace could not be resolved; \
                 refusing rather than treating the workspace as unrestricted"
            );
            Err(ServerError::Forbidden(
                "the organization context of the proposal's workspace could not be resolved \
                 (the server log says why); refusing rather than treating the workspace as \
                 unrestricted"
                    .to_string(),
            ))
        }
    }
}

/// The proof of the local owner a decision carried, if any: the approver
/// credential, or (operator decision Q) the person's GUI token or WebUI
/// session cookie ([`crate::data_auth::proposal_decision_ui_credential`]). The
/// value is what the decision records as its `credential`.
fn owner_credential(
    holds_approver_token: bool,
    ui_credential: Option<&ProposalDecisionUiCredential>,
) -> Option<&'static str> {
    if holds_approver_token {
        return Some(proposal::OWNER_CREDENTIAL_APPROVER_TOKEN);
    }
    ui_credential.map(|credential| match credential {
        ProposalDecisionUiCredential::GuiToken(_) => proposal::OWNER_CREDENTIAL_GUI_TOKEN,
        ProposalDecisionUiCredential::WebuiSession(_) => proposal::OWNER_CREDENTIAL_WEBUI_SESSION,
    })
}

/// Who is calling, and the org context their decision is checked against.
///
/// An authenticated principal maps to an org person by the identity chain
/// ([`crate::grantee_resolver::person_for_principal`], the function the grantee
/// resolver uses): the person whose `ah_user_ids` lists its subject, else the
/// person one of its active chat bindings in `tenant` names. No server reaches
/// that branch today (a multi-tenant server answers `404` to proposals, and a
/// single-user server's decisions carry no JWT principal); it shares the
/// resolver's chain so the two agree once one does (operator decision J). An
/// unauthenticated caller on the single-user default tenant is
/// the local owner and holds every grant (as in `crate::grantee_resolver`), so
/// the context is the unrestricted one, **when it proves it**
/// (`owner_credential`, from [`owner_credential`]); the third value is that
/// proof, which the decision records. `presents_webui_cookie` only changes the
/// refusal's reason, for a caller whose sole UI credential is a WebUI cookie
/// the server did not accept.
async fn approver_for(
    db: &std::sync::Arc<ah_local_db::Database>,
    principal: &RequestPrincipal,
    tenant: &TenantContext,
    org: OrgContext,
    owner_credential: Option<&'static str>,
    presents_webui_cookie: bool,
) -> ServerResult<(Approver, OrgContext, Option<&'static str>)> {
    Ok(match &principal.0 {
        Some(claims) => {
            let person =
                crate::grantee_resolver::person_for_principal(db, &org, &claims.sub, tenant).await;
            (
                Approver {
                    subject: claims.sub.clone(),
                    person,
                },
                org,
                None,
            )
        }
        None if tenant.org_id().as_str() == DEFAULT_TENANT_ID => {
            // The requesting agent reaches this API unauthenticated too, so
            // being unauthenticated is not enough to be the owner: a
            // credential only the owner's own tools hold is (the approver
            // credential, the person's GUI token, which the daemon mints only
            // for an unsandboxed peer, or the WebUI's session cookie, which
            // the sandbox hides with the browser's profile).
            let Some(credential) = owner_credential else {
                if presents_webui_cookie {
                    // A cookie the server did not accept: expired, or sent
                    // without the WebUI's proof of its own page, as a
                    // cross-site page's request would be (the SDS5 CSRF rule).
                    return Err(ServerError::Forbidden(
                        "the WebUI session cookie (`ah_ui_session`) decides a proposal only when \
                         the session is live and the request comes from the WebUI's own page \
                         (Sec-Fetch-Site: same-origin and X-AH-Requested-With: webui); sign in \
                         again with `ah webui --open`, or decide with `ah proposals approve|reject`"
                            .to_string(),
                    ));
                }
                return Err(ServerError::Forbidden(format!(
                    "deciding a proposal without signing in needs the local approver credential \
                     (the `{APPROVER_HEADER}` header, which `ah proposals approve|reject` reads \
                     from {APPROVER_TOKEN_FILE} in the connector proposal directory), the \
                     Electron GUI's token or the signed-in WebUI's session; a sandboxed agent \
                     holds none of them, so it cannot approve its own proposal"
                )));
            };
            (
                Approver {
                    subject: LOCAL_OWNER_SUBJECT.to_string(),
                    person: None,
                },
                ah_org_context::solo(),
                Some(credential),
            )
        }
        // A real tenant with no principal: bound to nobody, so it decides
        // nothing in a restricted org.
        None => (
            Approver {
                subject: "anonymous".to_string(),
                person: None,
            },
            org,
            None,
        ),
    })
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// Publish the `DraftApproval` notices of a proposal. Best-effort in the way
/// every notification here is: the proposal is durable and listable whether or
/// not an alert could be pushed, so a missing router (the OSS default with no
/// notification store) or a failed publish is logged, not an error.
///
/// Returns how many notices were published.
async fn publish_notices(
    state: &AppState,
    tenant: &TenantContext,
    notices: Vec<DraftApprovalNotice>,
) -> usize {
    use ah_notification_routing::{
        ContentFormat, NewNotification, NotificationKind, NotificationPayload,
        NotificationRecipient, NotificationSource, Trust, Urgency,
    };
    if notices.is_empty() {
        return 0;
    }
    let org_id = tenant.org_id().as_str().to_string();
    let Some(router) = crate::notification_routes::in_process_router(state, &org_id) else {
        tracing::info!(
            count = notices.len(),
            "no notification store is wired: connector proposal approvals are listable but not \
             pushed"
        );
        return 0;
    };
    let mut published = 0;
    for notice in notices {
        let recipient = match notice.recipient {
            NoticeRecipient::User(id) => NotificationRecipient::User(id),
            NoticeRecipient::Role(role) => NotificationRecipient::Role {
                org_id: org_id.clone(),
                role,
            },
        };
        let notification = NewNotification {
            recipient,
            kind: NotificationKind::DraftApproval,
            urgency: Urgency::Medium,
            source: NotificationSource::Infrastructure {
                component: "connector-tool-gateway".to_string(),
            },
            // The proposal's payload is whatever the agent put in the call.
            trust: Trust::External,
            payload: NotificationPayload {
                title: notice.title,
                body: Some(notice.body),
                body_format: ContentFormat::Text,
                attachments: Vec::new(),
                extras: notice.extras,
            },
            // Decisions arrive through `ah proposals` and the approve/reject
            // endpoints, not as a notification response.
            expect_response: false,
            response_schema: None,
            expires_at: None,
            correlation_id: Some(notice.correlation_id),
            idempotency_key: Some(notice.idempotency_key),
        };
        match router.publish(notification).await {
            Ok(_) => published += 1,
            Err(err) => tracing::warn!(error = %err, "failed to publish a proposal DraftApproval"),
        }
    }
    published
}

// ---------------------------------------------------------------------------
// Wire mapping
// ---------------------------------------------------------------------------

fn wire_receipt(receipt: &ExecutionReceipt) -> ProposalExecutionReceipt {
    ProposalExecutionReceipt {
        outcome: receipt.outcome.clone(),
        idempotency_key: receipt.idempotency_key.clone(),
        status: receipt.status,
        response: receipt.response.clone(),
        at: receipt.at.clone(),
        attempts: receipt.attempts,
    }
}

fn wire_execution(state: &ExecutionState) -> ProposalExecution {
    let (name, receipt, retryable, reason) = match state {
        ExecutionState::NotStarted => ("not_started", None, None, None),
        ExecutionState::Executing { .. } => ("executing", None, None, None),
        ExecutionState::Executed { receipt } => {
            ("executed", Some(wire_receipt(receipt)), None, None)
        }
        ExecutionState::Failed { receipt, retryable } => (
            "failed",
            Some(wire_receipt(receipt)),
            Some(*retryable),
            None,
        ),
        ExecutionState::Ambiguous { reason, .. } => ("ambiguous", None, None, Some(reason.clone())),
    };
    ProposalExecution {
        state: name.to_string(),
        receipt,
        retryable,
        reason,
    }
}

/// The wire view of a proposal record: everything but the workspace's absolute
/// path.
pub(crate) fn to_wire(record: &ProposalRecord) -> Proposal {
    let outcome = match record.routing.outcome {
        proposal::RoutingOutcome::Unrestricted => "unrestricted",
        proposal::RoutingOutcome::Routed => "routed",
        proposal::RoutingOutcome::EnvelopeExhausted => "envelope_exhausted",
        proposal::RoutingOutcome::NoApprover => "no_approver",
    };
    Proposal {
        id: record.id.clone(),
        extension: record.extension.clone(),
        department: record.department.clone(),
        tool: record.tool.clone(),
        approval_category: record.approval_category.clone(),
        arguments: record.arguments.clone(),
        amount_usd: record.amount_usd,
        session_id: record.session_id.clone(),
        policy_revision: None,
        artifact_path: record.artifact_path.clone(),
        summary: record.summary.clone(),
        supporting_documents: record.supporting_documents.clone(),
        created_at: record.created_at.clone(),
        routing: ProposalRouting {
            category: record.routing.category.clone(),
            amount_usd: record.routing.amount_usd,
            chain: record.routing.chain.clone(),
            levels: record
                .routing
                .levels
                .iter()
                .map(|level| ProposalRoutedLevel {
                    role: level.role.clone(),
                    people: level.people.clone(),
                    covering: level.covering.clone(),
                    role_covers: level.role_covers,
                })
                .collect(),
            notify_level: record.routing.notify_level,
            outcome: outcome.to_string(),
        },
        status: match record.status {
            proposal::ProposalStatus::Pending => ProposalStatus::Pending,
            proposal::ProposalStatus::Approved => ProposalStatus::Approved,
            proposal::ProposalStatus::Rejected => ProposalStatus::Rejected,
        },
        decision: record.decision.as_ref().map(|decision| ProposalDecisionInfo {
            subject: decision.subject.clone(),
            person: decision.person.clone(),
            at: decision.at.clone(),
            note: decision.note.clone(),
            credential: decision.credential.clone(),
        }),
        escalations: record
            .escalations
            .iter()
            .map(|escalation| ProposalEscalation {
                from_subject: escalation.from_subject.clone(),
                from_person: escalation.from_person.clone(),
                to_role: escalation.to_role.clone(),
                at: escalation.at.clone(),
            })
            .collect(),
        execution: wire_execution(&record.execution),
    }
}

// ---------------------------------------------------------------------------
// POST /api/v1/proposals — the gateway
// ---------------------------------------------------------------------------

/// Whether `name` is an Extension name (a slug), before it is used to look up a
/// directory.
fn is_extension_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The `[connector_policy]` of the installed (or built-in) connector `name`.
///
/// The policy comes from the server's own Extension store, never from the
/// request: the three tiers are the consent boundary, and a caller must not be
/// able to describe its own.
fn connector_policy(name: &str) -> ServerResult<ah_extensions::ConnectorPolicy> {
    if !is_extension_name(name) {
        return Err(ServerError::BadRequest(format!(
            "'{name}' is not an Extension name"
        )));
    }
    let store =
        InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots());
    let manifest = store
        .layered()
        .manifest(name)
        .map_err(|err| ServerError::UnprocessableEntity(format!("Extension '{name}': {err:#}")))?
        .ok_or_else(|| ServerError::NotFound(format!("Extension '{name}' is not installed")))?;
    if !manifest.has_category(ah_extensions::SAAS_CONNECTOR_CATEGORY) {
        return Err(ServerError::UnprocessableEntity(format!(
            "Extension '{name}' is not a saas-connector, so it has no tool policy"
        )));
    }
    manifest.connector_policy.ok_or_else(|| {
        ServerError::UnprocessableEntity(format!(
            "Extension '{name}' declares no [connector_policy]"
        ))
    })
}

/// The workspace of the live session `session_id`, as this server recorded it:
/// where a proposal that session makes is held (operator decision B,
/// `specs/Department-SaaS-Connectors.md` §"Approval Proposals", "Which
/// workspace").
///
/// Refused, and nothing is written, when the id is blank (`400`), the server
/// knows no such session in the caller's tenant (`403`), the session has ended
/// (`403`), or its record names no workspace that is an existing absolute
/// directory (`422`). The answers name only the session id the caller sent,
/// never a path: a caller learns nothing about the filesystem from them.
async fn session_workspace(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> ServerResult<PathBuf> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err(ServerError::BadRequest(
            "session_id is required: a proposal is held for the session that made it".to_string(),
        ));
    }
    // The session store's projection, not the raw `sessions.workspace_path`
    // column: for a daemon task it carries the workspace the executor
    // provisioned (`runtime_config.workspace.mountPath`), the directory the
    // agent actually runs in, which the column does not record.
    let session = state
        .session_store
        .get_session_for_tenant(
            session_id,
            tenant.org_id().as_ref(),
            state.config.deployment_mode == DeploymentMode::SingleUser,
        )
        .await?
        .ok_or_else(|| {
            ServerError::Forbidden(format!(
                "session '{session_id}' is not a session this server knows; a proposal is held \
                 only for a known session"
            ))
        })?;
    if session.session.status.is_terminal() {
        return Err(ServerError::Forbidden(format!(
            "session '{session_id}' has ended; a proposal is held only for a live session"
        )));
    }
    // A session that recorded no workspace is projected with the placeholder
    // mount path `/tmp/workspace` (`models.rs`, as the executor also treats it):
    // that is no workspace, not a directory to write into.
    const PLACEHOLDER_MOUNT_PATH: &str = "/tmp/workspace";
    let mount_path = session.session.workspace.mount_path.trim();
    let workspace = PathBuf::from(mount_path);
    if mount_path == PLACEHOLDER_MOUNT_PATH || !workspace.is_absolute() || !workspace.is_dir() {
        return Err(ServerError::UnprocessableEntity(format!(
            "session '{session_id}' has no workspace directory recorded; nowhere to hold the \
             proposal"
        )));
    }
    Ok(workspace)
}

fn proposal_error(error: ProposalError) -> ServerError {
    match error {
        ProposalError::NotWriteGated { .. } => ServerError::UnprocessableEntity(error.to_string()),
        ProposalError::InvalidArguments(_)
        | ProposalError::Amount(_)
        | ProposalError::UnsafePath(_) => ServerError::BadRequest(error.to_string()),
        ProposalError::Artifact(_) => ServerError::Internal(error.to_string()),
    }
}

/// The top-level capabilities one write-gated call of `rule` with `arguments`
/// may run under, given the option values the server resolved from scopes the
/// agent cannot write (`None`: it resolved none). The call itself runs under
/// each one's tool capability for its tool ([`candidate_tool_capabilities`]).
///
/// - **Trusted options:** the one capability [`select_capability`] selects,
///   as decision O specifies ("The server selects").
/// - **No trusted options** (always, today: this server resolves no `json`
///   option of a connector from a trusted scope; `ExtensionManifest::resolve_options`
///   leaves every `json` option to the consumer that declared it, and none
///   reads one): the server cannot tell whether an `escalate` condition
///   really matches, so the call is judged under **every** capability it
///   could be selected under: the rule's own, then each condition's, in
///   order and without repeats. The caller takes the strictest effect among
///   them ([`refuse_a_denied_call`]).
///
/// Selecting the condition's capability alone would not be fail-closed. A
/// condition's capability refines the rule's, but a refinement inherits the
/// stricter effect of what it refines only when the admin wrote no entry for
/// the refinement itself (APR-AREQ7), and an organization cap on a capability
/// matches it by its exact name only. So `{"docs.suggest": denied,
/// "docs.suggest.legal": approval}`, or an org cap `docs.suggest = denied`,
/// leave the refinement looser than the rule's own capability.
fn candidate_capabilities<'r>(
    rule: &'r ah_extensions::WriteGatedToolRule,
    arguments: &Value,
    trusted_options: Option<&std::collections::BTreeMap<String, Value>>,
) -> Vec<&'r str> {
    if let Some(options) = trusted_options {
        return vec![select_capability(rule, arguments, options).capability];
    }
    let mut candidates = vec![rule.capability.as_str()];
    for condition in &rule.escalate {
        if !candidates.contains(&condition.capability.as_str()) {
            candidates.push(condition.capability.as_str());
        }
    }
    candidates
}

/// The capabilities a write-gated call of `rule` of the connector
/// `extension` is judged under: the tool capability, for the rule's tool, of
/// each top-level capability [`candidate_capabilities`] gives, in the same
/// order (`specs/Department-SaaS-Connectors.md` § "Capability sets", "Each
/// operation's capability": "a write-gated call has the tool capability, for
/// its tool, of the top-level capability its rule selects"). Its entry is
/// found from the tool capability through its connector and top-level sets,
/// so a set's entry, its `exclude` and `admitted`, and the entries of its
/// members all apply. Each comes with the top-level capability it derives
/// from.
fn candidate_tool_capabilities(
    extension: &str,
    rule: &ah_extensions::WriteGatedToolRule,
    arguments: &Value,
    trusted_options: Option<&std::collections::BTreeMap<String, Value>>,
) -> Vec<(String, String)> {
    candidate_capabilities(rule, arguments, trusted_options)
        .into_iter()
        .map(|top| {
            (
                ah_extensions::capability::operation_capability(extension, top, &rule.tool),
                top.to_string(),
            )
        })
        .collect()
}

/// A write-gated call the capability policy denies: the candidate capability
/// whose effect is `denied` and the entry that made it so
/// ([`current_denial`]).
struct Denial {
    /// The tool of the call.
    tool: String,
    /// The capability denied: the tool capability, for the call's tool, of
    /// the rule's own capability or of a capability one of its `escalate`
    /// conditions selects.
    capability: String,
    /// Every capability the call was judged under (tool capabilities), in
    /// order.
    candidates: Vec<String>,
    /// Whether `capability` derives from the rule's own capability.
    own: bool,
    /// The key (or source) that produced `denied`.
    key: String,
    /// The workspace policy revision it was resolved under.
    revision: u64,
    /// The workspace policy record, when one was ever written.
    policy_id: Option<ah_local_db::LoginRequestId>,
}

impl Denial {
    /// What the refusal says about an escalated capability: empty for the
    /// rule's own.
    fn escalated(&self) -> String {
        if self.own {
            return String::new();
        }
        format!(
            " (a capability an escalate condition of the rule selects; the server holds no \
             trusted option values to tell whether the condition matches, so the call is judged \
             under the strictest of {})",
            self.candidates.join(", ")
        )
    }

    /// The capability, the policy entry and the revision that denied the
    /// call, as every refusal and record names them.
    fn why(&self) -> String {
        format!(
            "the capability '{capability}'{escalated} is denied by workspace policy revision \
             {revision} (key {key})",
            capability = self.capability,
            escalated = self.escalated(),
            revision = self.revision,
            key = self.key,
        )
    }

    /// The `403` `capability-denied` answer, with `detail`.
    fn error(&self, detail: String) -> ServerError {
        ServerError::ConnectorCapabilityDenied {
            detail,
            capability: self.capability.clone(),
            key: self.key.clone(),
            policy_revision: self.revision,
        }
    }

    /// The subject a rejection by the policy records:
    /// `policy:<policy id>@<revision>`, the settlement subject of APR-AREQ9,
    /// with `default` for the id when no workspace policy record was ever
    /// written (the effect is then `standard`'s and the caps').
    fn subject(&self) -> String {
        match self.policy_id {
            Some(id) => format!("policy:{}@{}", id.0, self.revision),
            None => format!("policy:default@{}", self.revision),
        }
    }

    /// The note APR-AREQ10 gives a step the policy rejects.
    fn note(&self) -> String {
        format!("denied by policy, revision {}", self.revision)
    }
}

/// Whether the capability policy now denies a write-gated call of `rule` with
/// `arguments`, made by session `session_id`: the server's own check
/// (`specs/Department-SaaS-Connectors.md` § "What each effect does to a
/// connector call", "`denied`"), run when the call is held
/// ([`refuse_a_denied_call`]), before a person's approval takes effect, and
/// before an approved call is sent ([`decide`]).
///
/// The rule is the one in this server's own Extension store, and the
/// capability is never taken from the request or the proposal record ("The
/// server selects"). Each candidate capability, the tool capability of the
/// call's tool under a top-level capability the rule may select
/// ([`candidate_tool_capabilities`]), is resolved as the operation
/// `(capability, write_gated)` in the `session`
/// context by the server's resolution, with its registry, the session's
/// workspace policy and the caps
/// ([`crate::handlers::capability_policy::connector_operation_effect`]), and
/// the call takes the strictest effect: `denied` over `approval` over
/// `unattended` (the first candidate wins a tie, so the rule's own capability
/// is named when it is as strict as any). `None` unless that effect is
/// `denied`.
///
/// **Only `denied` changes anything.** `approval` and `unattended` alike are
/// decided by a person, exactly as before: settling an `unattended` write by
/// the policy (`decision.kind = policy`, its limits and cancel window,
/// APR-AREQ9 and APR-AREQ10) is not built.
async fn current_denial(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
    extension: &str,
    rule: &ah_extensions::WriteGatedToolRule,
    arguments: &Value,
) -> ServerResult<Option<Denial>> {
    // No option value is resolved from a trusted scope yet (see
    // `candidate_capabilities`), so the call is judged under every candidate.
    let trusted_options = None;
    let candidates = candidate_tool_capabilities(extension, rule, arguments, trusted_options);
    let mut strictest: Option<(
        &(String, String),
        crate::handlers::capability_policy::ConnectorOperationEffect,
    )> = None;
    for candidate in &candidates {
        let decided = crate::handlers::capability_policy::connector_operation_effect(
            state,
            tenant,
            session_id,
            &candidate.0,
            ah_extensions::connector_capability::ConnectorTier::WriteGated.token(),
        )
        .await?;
        if strictest.as_ref().is_none_or(|(_, held)| decided.effect > held.effect) {
            strictest = Some((candidate, decided));
        }
    }
    let Some(((capability, top), decided)) = strictest else {
        return Ok(None);
    };
    if decided.effect != ah_rest_api_contract::Effect::Denied {
        return Ok(None);
    }
    Ok(Some(Denial {
        tool: rule.tool.clone(),
        capability: capability.clone(),
        candidates: candidates.iter().map(|(tool, _)| tool.clone()).collect(),
        own: *top == rule.capability,
        key: decided.key(),
        revision: decided.revision,
        policy_id: decided.policy_id,
    }))
}

/// Refuse a write-gated call of `rule` with `arguments`, made by session
/// `session_id`, when the capability policy denies it ([`current_denial`];
/// `specs/Department-SaaS-Connectors.md` § "What each effect does to a
/// connector call": "`denied`: refused with `403` `capability-denied`, and no
/// proposal is held [...] this is the server's own check"). The refusal names
/// the capability and the key that produced `denied`.
async fn refuse_a_denied_call(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    extension: &str,
    rule: &ah_extensions::WriteGatedToolRule,
    arguments: &Value,
) -> ServerResult<()> {
    let Some(denial) =
        current_denial(state, tenant, Some(session_id), extension, rule, arguments).await?
    else {
        return Ok(());
    };
    tracing::info!(
        target: "ah_audit",
        event = "connector_call_denied",
        session = %session_id,
        tool = %rule.tool,
        capability = %denial.capability,
        key = %denial.key,
        policy_revision = denial.revision,
        "a write-gated connector call was refused by the capability policy; nothing was held"
    );
    Err(denial.error(format!(
        "{tool} was not held: {why}; no proposal was held, and only a change of the policy lets \
         this call through",
        tool = rule.tool,
        why = denial.why(),
    )))
}

/// The write-gated rule of `record`'s tool, re-read from this server's own
/// Extension store ([`connector_policy`]), never from the proposal record: the
/// rule the policy re-check before an approval and before a run judges
/// ([`current_denial`]).
///
/// Refused before anything is claimed when the store no longer holds the
/// connector (`404`), or no longer holds the tool as write-gated (`422`): with
/// no rule there is nothing to check the policy against, so the call is not
/// approved or run rather than run unchecked.
fn write_gated_rule(record: &ProposalRecord) -> ServerResult<ah_extensions::WriteGatedToolRule> {
    let policy = connector_policy(&record.extension)?;
    match evaluate_connector_tool(&policy, &record.tool) {
        ConnectorToolDecision::WriteGated(rule) => Ok(rule.clone()),
        _ => Err(ServerError::UnprocessableEntity(format!(
            "'{tool}' is no longer a write-gated tool of Extension '{extension}', so its \
             capability cannot be checked; the proposal was not approved or run",
            tool = record.tool,
            extension = record.extension,
        ))),
    }
}

/// The execution state of an approved call the executor did not send, after
/// its claim: `reason` says why. An effect an earlier claim may already have
/// sent (`may_have_sent`) stays [`ExecutionState::Ambiguous`], so no later
/// approval sends it blindly; otherwise it is [`ExecutionState::Failed`],
/// retryable because nothing was sent, with a `dispatch_failed` receipt whose
/// response is `reason`.
fn not_sent(
    record: &ProposalRecord,
    reason: String,
    attempts: u32,
    may_have_sent: bool,
) -> ExecutionState {
    if may_have_sent {
        return ExecutionState::Ambiguous {
            since: proposal::rfc3339(Utc::now()),
            reason: format!(
                "{reason}; an earlier attempt may have reached the receiver, so the outcome is \
                 still unknown"
            ),
            // This claim sent nothing: the sends so far are the earlier ones.
            attempts: attempts.saturating_sub(1),
        };
    }
    ExecutionState::Failed {
        receipt: receipt(
            record,
            "dispatch_failed",
            None,
            Value::String(reason),
            attempts,
        ),
        retryable: true,
    }
}

/// Whether any claim of proposal `id` other than the live one, `claim`, may
/// have sent the call: an effect-log entry that was never closed (its executor
/// stopped or outlived its lease), or whose outcome is anything but a
/// `failed` that nothing reached (`dispatch_failed`, retryable). An `executed`
/// or `ambiguous` entry, a superseded late outcome included, counts as sent.
///
/// The effect log is the store's own record of every claim, written in the
/// transaction that takes each one, so it is the one place an earlier send is
/// never overwritten (the record keeps only the latest state); a sticky marker
/// on the record would duplicate it. It is read while `claim` is live, when no
/// other claim can be taken: an earlier executor may still record a late
/// outcome, but an entry read as open already counts as sent. A log that
/// cannot be read counts as sent too (fail closed): the call then stays
/// `ambiguous` rather than being rejected as "nothing sent".
async fn an_earlier_claim_may_have_sent(store: &ProposalStore, id: &str, claim: &str) -> bool {
    let effects = match store.effects(id).await {
        Ok(effects) => effects,
        Err(error) => {
            tracing::warn!(
                proposal_id = %id,
                %error,
                "the effect log could not be read; an earlier claim is taken to have sent the call"
            );
            return true;
        }
    };
    effects.iter().filter(|effect| effect.claim_token != claim).any(|effect| {
        match &effect.outcome {
            None => true,
            Some(outcome) => !matches!(
                serde_json::from_str::<ExecutionState>(&outcome.result),
                Ok(ExecutionState::Failed {
                    retryable: true,
                    ..
                })
            ),
        }
    })
}

/// Hold a write-gated tool call as an approval proposal.
#[utoipa::path(
    post,
    path = "/api/v1/proposals",
    request_body = CreateProposalRequest,
    responses(
        (status = 201, description = "The call was held; the external API was not called", body = CreateProposalResponse),
        (status = 400, description = "No session_id, invalid arguments, a missing or malformed amount, or an unsafe path"),
        (status = 403, description = "The session is unknown to this server or has ended, or the capability policy denies the call (problem type `capability-denied`, naming the capability, the key and the policy revision in `errors`); nothing was held"),
        (status = 404, description = "No such connector, or the server is multi-tenant"),
        (status = 422, description = "The tool is not a write-gated tool of the connector, the session records no workspace, its organization configuration does not resolve, or its connector changed while the call was judged so that its capability is not yet in the server's registry (retry)"),
        (status = 500, description = "The proposal could not be recorded")
    ),
    tag = "proposals"
)]
pub async fn create_proposal(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<CreateProposalRequest>,
) -> ServerResult<(StatusCode, Json<CreateProposalResponse>)> {
    ensure_supported(&state)?;
    // Operator decision B: the proposal belongs to the session that made it,
    // and its workspace (hence its artifact's directory and the org context
    // that routes it) is the one the server recorded for that session. A
    // caller cannot name a workspace.
    let workspace = session_workspace(&state, &tenant_ctx, &request.session_id).await?;
    let policy = connector_policy(&request.extension)?;
    // The server's own capability check, before anything is held (a tool
    // that is not write-gated is refused by the hold below, `422`).
    if let ConnectorToolDecision::WriteGated(rule) = evaluate_connector_tool(&policy, &request.tool)
    {
        Box::pin(refuse_a_denied_call(
            &state,
            &tenant_ctx,
            request.session_id.trim(),
            &request.extension,
            rule,
            &request.arguments,
        ))
        .await?;
    }
    let org = org_context(&state, &tenant_ctx, &workspace).await.map_err(|err| match err {
        ServerError::Forbidden(message) => ServerError::UnprocessableEntity(message),
        other => other,
    })?;
    // Fail closed when the owner never initialized the directory of the
    // approver credential: nobody could decide the proposal as the owner, and
    // the server's state is not what it must be.
    open_credential_dir(&state)?;

    let extension = request.extension.clone();
    let held = blocking(move || {
        proposal::hold_write_gated_call(
            HoldRequest {
                extension: &extension,
                policy: &policy,
                tool: &request.tool,
                arguments: request.arguments,
                session_id: Some(request.session_id.trim()),
                supporting_documents: request.supporting_documents,
                workspace_root: &workspace,
            },
            &HoldContext {
                org: &org,
                now: Utc::now(),
            },
        )
    })
    .await?
    .map_err(proposal_error)?;
    // Recorded before anyone is told or the agent is answered; a proposal
    // that cannot be recorded is abandoned, its artifact removed.
    if let Err(error) = proposal_store(&state, &tenant_ctx).insert(&held.record).await {
        let abandoned = held.clone();
        blocking(move || abandoned.abandon()).await?;
        tracing::error!(
            proposal_id = %held.record.id,
            %error,
            "a held proposal could not be recorded; its artifact was removed"
        );
        return Err(store_error(error));
    }

    let published = publish_notices(&state, &tenant_ctx, held.notices.clone()).await;
    tracing::info!(
        proposal_id = %held.record.id,
        tool = %held.record.tool,
        category = %held.record.approval_category,
        notified = published,
        "held a write-gated tool call as an approval proposal"
    );
    let answer = held.agent_answer();
    let policy_revision = Box::pin(proposal_policy_revision(
        &state,
        &tenant_ctx,
        held.record.session_id.as_deref(),
    ))
    .await;
    let mut proposal = to_wire(&held.record);
    proposal.policy_revision = policy_revision;
    Ok((
        StatusCode::CREATED,
        Json(CreateProposalResponse {
            status: "proposal_queued".to_string(),
            proposal_id: held.record.id.clone(),
            artifact_path: held.record.artifact_path.clone(),
            approval_category: answer["approval_category"].as_str().unwrap_or_default().to_string(),
            proposal,
            policy_revision,
        }),
    ))
}

// ---------------------------------------------------------------------------
// GET
// ---------------------------------------------------------------------------

/// Filters of `GET /api/v1/proposals`.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProposalListQuery {
    /// Only proposals of this department (`finance`).
    pub department: Option<String>,
    /// Only proposals in this state: `pending`, `approved` or `rejected`.
    pub status: Option<String>,
}

/// List write-gated tool proposals, oldest first.
#[utoipa::path(
    get,
    path = "/api/v1/proposals",
    params(ProposalListQuery),
    responses(
        (status = 200, description = "The matching proposals", body = ProposalListResponse),
        (status = 400, description = "An unknown status filter")
    ),
    tag = "proposals"
)]
pub async fn list_proposals(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ProposalListQuery>,
) -> ServerResult<Json<ProposalListResponse>> {
    ensure_supported(&state)?;
    let status = match query.status.as_deref() {
        None => None,
        Some(token) => Some(proposal::ProposalStatus::parse(token).ok_or_else(|| {
            ServerError::BadRequest(format!(
                "unknown status '{token}': expected pending, approved or rejected"
            ))
        })?),
    };
    let entries = proposal_store(&state, &tenant_ctx)
        .list(status, query.department.as_deref())
        .await
        .map_err(store_error)?;
    let proposals = entries
        .into_iter()
        .filter_map(|entry| match entry {
            Ok(record) => Some(record),
            Err(err) => {
                tracing::warn!(error = %err, "skipping an unreadable stored proposal");
                None
            }
        })
        .map(|record| to_wire(&record))
        .collect();
    Ok(Json(ProposalListResponse { proposals }))
}

/// One proposal.
#[utoipa::path(
    get,
    path = "/api/v1/proposals/{id}",
    params(("id" = String, Path, description = "The proposal id (`prop_<ULID>`)")),
    responses(
        (status = 200, description = "The proposal", body = Proposal),
        (status = 400, description = "Not a proposal id"),
        (status = 404, description = "No such proposal")
    ),
    tag = "proposals"
)]
pub async fn get_proposal(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<Proposal>> {
    ensure_supported(&state)?;
    let record = proposal_store(&state, &tenant_ctx).get(&id).await.map_err(store_error)?;
    let mut proposal = to_wire(&record);
    proposal.policy_revision = Box::pin(proposal_policy_revision(
        &state,
        &tenant_ctx,
        record.session_id.as_deref(),
    ))
    .await;
    Ok(Json(proposal))
}

/// The current revision of the capability policy session `session_id`'s
/// workspace reads, carried by every answer to the gateway about a held call
/// (`specs/Interactive-Login-Requests.md` APR-AREQ11). `None` when it cannot
/// be read: the answer is still given, without it.
async fn proposal_policy_revision(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
) -> Option<u64> {
    let workspace = match session_id {
        Some(session) => crate::handlers::capability_policy::session_workspace(
            state.db.as_ref(),
            tenant,
            session,
        )
        .await
        .ok()?,
        None => None,
    };
    crate::handlers::capability_policy::policy_revision(
        state.db.as_ref(),
        tenant,
        workspace.as_deref(),
    )
    .await
    .ok()
}

// ---------------------------------------------------------------------------
// Deciding
// ---------------------------------------------------------------------------

/// What the locked transition of a decision did.
enum Claim {
    /// A pending proposal was approved; its effect is claimed.
    Approved(ProposalRecord),
    /// A pending proposal was rejected.
    Rejected(ProposalRecord),
    /// A person approved a pending proposal whose capability the policy now
    /// denies: the policy rejected it instead (APR-AREQ10).
    RejectedByPolicy(ProposalRecord),
    /// An approved proposal's unfinished effect was claimed again; `prior` is
    /// what it was before the claim (whether an earlier attempt may have
    /// reached the receiver).
    Resumed {
        record: ProposalRecord,
        prior: ExecutionState,
    },
    /// The caller may not approve this amount: the attempt was recorded and
    /// escalated.
    Escalated {
        error: DecisionError,
        record: ProposalRecord,
        notices: Vec<DraftApprovalNotice>,
        escalation_index: Option<usize>,
    },
}

/// A refusal of the locked transition.
enum Refusal {
    Decision(DecisionError),
    Claim(ExecutionClaimError),
}

impl From<Refusal> for ServerError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Decision(error @ DecisionError::AlreadyDecided { .. }) => {
                ServerError::Conflict(error.to_string())
            }
            Refusal::Decision(error) => ServerError::Forbidden(error.to_string()),
            Refusal::Claim(error) => ServerError::Conflict(error.to_string()),
        }
    }
}

/// What an approval runs its held call against: the integration action
/// registered under the tool's name when there is one, otherwise the
/// connector's own stdio MCP server, started by this server for the call
/// (`specs/Department-SaaS-Connectors.md` § "Approval Proposals",
/// "Execution").
#[derive(Clone)]
enum ExecutionTarget {
    Action(RegisteredIntegrationAction),
    Stdio(StdioTarget),
}

/// The connector server an approval runs its call against when no action is
/// registered for the tool (M7e; [`crate::operation_effects::call_stdio_connector`]).
#[derive(Clone)]
struct StdioTarget {
    /// What the server's `ah extensions connector-call` runs, planned from
    /// this server's own Extension store.
    // Off Unix the call is refused as `NotSent`, but the target is still
    // planned so a connector that cannot be planned is refused (`422`) before
    // anything is claimed, as on Unix.
    plan: ApprovedCallPlan,
    /// The tool's rule declares the connector's server idempotent for it.
    idempotent: bool,
    /// Where each attempt's run directory is made: `calls/` inside the
    /// connector proposal directory (`stdio_run_dir`, Unix only).
    #[cfg_attr(not(unix), allow(dead_code))] // as `plan`
    calls_dir: PathBuf,
}

/// How long the stdio executor waits for a connector's server to answer
/// `initialize` (its sandbox and broker are started first).
const STDIO_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// How long the stdio executor waits for the answer to the call.
const STDIO_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The execution target of `record`'s tool: its registered integration
/// action, else its connector's stdio server ([`stdio_target`]). Refused
/// (`422`) when there is neither, before anything is claimed.
async fn execution_target(
    state: &AppState,
    tenant: &TenantContext,
    record: &ProposalRecord,
) -> ServerResult<ExecutionTarget> {
    if let Some(action) = state.config.operations.integration_actions.get(&record.tool) {
        return Ok(ExecutionTarget::Action(action.clone()));
    }
    stdio_target(state, tenant, record)
        .await
        .map(ExecutionTarget::Stdio)
        .map_err(|why| {
            ServerError::UnprocessableEntity(format!(
                "no integration action is registered for tool '{tool}' (the operator registers one \
             as [operations.integration-actions.\"{tool}\"]), and its connector's own server \
             cannot run it: {why}",
                tool = record.tool
            ))
        })
}

/// Plan the stdio call of `record` (M7e, operator decision I).
///
/// The command is the one **this server's own Extension store** declares for
/// the proposal's connector: the store [`connector_policy`] reads, never the
/// request, the proposal record or the session's workspace, so an agent
/// cannot choose what an approval runs. The sandbox profile is the requesting
/// session's, as this server recorded it ([`session_sandbox_profile`]).
async fn stdio_target(
    state: &AppState,
    tenant: &TenantContext,
    record: &ProposalRecord,
) -> Result<StdioTarget, String> {
    let name = record.extension.clone();
    if !is_extension_name(&name) {
        return Err(format!("'{name}' is not an Extension name"));
    }
    let resolved = blocking(move || {
        InstalledWithBuiltins::with_default_ah_lib(ah_extensions::store::extensions_store_roots())
            .layered()
            .resolve(&name)
            .map_err(|err| format!("{err:#}"))
    })
    .await
    .map_err(|err| err.to_string())??;
    let (manifest, source) =
        resolved.ok_or_else(|| format!("Extension '{}' is not installed", record.extension))?;
    let builtin = matches!(source, ah_extensions::builtin::ExtensionSource::Builtin(_));
    let sandbox = session_sandbox_profile(state, tenant, record.session_id.as_deref()).await?;
    // The session's trust class, grant marker and frozen binding list, from
    // this server's own record of the session (platform TPWI connector hosts
    // rule 9; DSC M8 item 6), never from the proposal or the request. A record
    // that cannot be read refuses the call rather than reading as none.
    let session = crate::session_connector_record::approved_call_session(
        &state.db,
        tenant,
        record.session_id.as_deref(),
        crate::session_connector_record::server_under_third_party_grant(),
    )
    .await
    .map_err(|err| format!("the requesting session's connector record cannot be read: {err:#}"))?;
    let plan = approved_call::plan_approved_call(
        &record.extension,
        &record.id,
        &manifest,
        builtin,
        sandbox,
        session,
    )
    .map_err(|err| err.to_string())?;
    let calls_dir = proposal_dir(state).map_err(|err| err.to_string())?.join(STDIO_CALLS_DIR_NAME);
    Ok(StdioTarget {
        idempotent: approved_call::tool_is_idempotent(&manifest, &record.tool),
        plan,
        calls_dir,
    })
}

/// The requesting session's sandbox profile as the call's sandbox applies it:
/// its recorded posture and container and KVM settings. A session this server
/// does not know (any more), or one that recorded no sandbox configuration,
/// gets the local default profile: the dynamic posture, no containers, no KVM.
/// The call runs in a sandbox either way.
///
/// # Errors
///
/// The session's sandbox hides or overlays a place ([`approved_call_sandbox`]).
async fn session_sandbox_profile(
    state: &AppState,
    tenant: &TenantContext,
    session_id: Option<&str>,
) -> Result<ApprovedCallSandbox, String> {
    let Some(session_id) = session_id else {
        return Ok(ApprovedCallSandbox::default());
    };
    let session = state
        .session_store
        .get_session_for_tenant(
            session_id,
            tenant.org_id().as_ref(),
            state.config.deployment_mode == DeploymentMode::SingleUser,
        )
        .await;
    let config = match session {
        Ok(Some(session)) => session.session.sandbox,
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(
                session_id,
                error = %err,
                "the requesting session could not be read; the approved call runs in the default \
                 sandbox profile"
            );
            None
        }
    };
    approved_call_sandbox(&config.unwrap_or_default())
}

/// `config` as an approved call's sandbox applies it. That sandbox takes no
/// hidden and no overlaid place, so a list of them is refused, naming the
/// setting (`ah_config_types::sandbox::path_lists_refusal`).
fn approved_call_sandbox(
    config: &ah_rest_api_contract::SandboxConfig,
) -> Result<ApprovedCallSandbox, String> {
    if let Some((_, why)) = ah_config_types::sandbox::path_lists_refusal(
        ah_config_types::sandbox::PathListLauncher::Neither("an approved connector call"),
        &config.blacklist_paths,
        &config.overlay_paths,
    ) {
        return Err(why);
    }
    Ok(ApprovedCallSandbox {
        static_mode: config.mode == Some(ah_rest_api_contract::SandboxMode::Static),
        allow_containers: config.containers.unwrap_or(false),
        allow_kvm: config.allow_kvm.unwrap_or(false),
    })
}

/// The MCP `tools/call` request the held call is sent as.
fn tool_call_body(record: &ProposalRecord) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": record.id,
        "method": "tools/call",
        "params": { "name": record.tool, "arguments": record.arguments },
    })
}

/// Whether a 2xx answer reports that the tool itself failed: a JSON-RPC
/// `error`, or an MCP result with `isError: true`. The receiver answered, so
/// the effect is not ambiguous; it just did not happen.
fn tool_reported_failure(body: &Value) -> bool {
    body.get("error").is_some_and(|error| !error.is_null())
        || body.pointer("/result/isError").and_then(Value::as_bool) == Some(true)
}

fn receipt(
    record: &ProposalRecord,
    outcome: &str,
    status: Option<u16>,
    response: Value,
    attempts: u32,
) -> ExecutionReceipt {
    ExecutionReceipt {
        outcome: outcome.to_string(),
        idempotency_key: record.id.clone(),
        status,
        response,
        at: proposal::rfc3339(Utc::now()),
        attempts,
    }
}

/// What to do about an effect that may have reached the receiver.
enum Recovery {
    /// Send again, under the same idempotency key.
    Resend,
    /// The question is settled (or stays open): record this.
    Done(ExecutionState),
}

/// Decide how to proceed after an attempt whose outcome is unknown, only as
/// the action's registration allows (`specs/Graph-Workflows.md` §"Lowering and
/// durable execution"): re-send to an idempotent receiver (it deduplicates on
/// the key), or look the effect up and, if it did not happen, send again;
/// otherwise the outcome stays [`ExecutionState::Ambiguous`] and **nothing is
/// sent**, because sending could do the effect twice.
async fn recover(
    record: &ProposalRecord,
    action: &RegisteredIntegrationAction,
    attempts: u32,
    reason: String,
) -> Recovery {
    let ambiguous = |reason: String| {
        Recovery::Done(ExecutionState::Ambiguous {
            since: proposal::rfc3339(Utc::now()),
            reason,
            attempts,
        })
    };
    if action.idempotent && attempts < MAX_SEND_ATTEMPTS {
        return Recovery::Resend;
    }
    match operation_effects::lookup(action, &record.id, action.timeout).await {
        Some(LookupOutcome::Performed { body }) => Recovery::Done(ExecutionState::Executed {
            receipt: receipt(record, "effect_performed", Some(200), body, attempts),
        }),
        Some(LookupOutcome::NotPerformed) if attempts < MAX_SEND_ATTEMPTS => Recovery::Resend,
        Some(LookupOutcome::NotPerformed) => ambiguous(format!(
            "{reason}; the lookup says it was not performed, but the retries ran out"
        )),
        Some(LookupOutcome::Unknown(why)) => ambiguous(format!("{reason}; {why}")),
        None => ambiguous(reason),
    }
}

/// Whether an HTTP status is a gateway's (`502 Bad Gateway`, `503 Service
/// Unavailable`, `504 Gateway Timeout`), which says nothing about whether the
/// connector behind it performed the call
/// (<https://www.rfc-editor.org/rfc/rfc9110#section-15.6>).
fn is_gateway_failure(status: u16) -> bool {
    matches!(status, 502..=504)
}

/// Send the held call and classify what came back.
///
/// `may_have_sent` is true when an earlier claim of this proposal may already
/// have reached the receiver (its claim lapsed, or it ended ambiguous): the
/// call is then **not** sent blindly but goes through [`recover`] first.
async fn perform(
    record: &ProposalRecord,
    action: &RegisteredIntegrationAction,
    mut attempts: u32,
    may_have_sent: bool,
) -> ExecutionState {
    let body = tool_call_body(record);
    if may_have_sent {
        let reason = "an earlier attempt may have reached the receiver".to_string();
        match recover(record, action, attempts, reason).await {
            Recovery::Resend => {}
            Recovery::Done(state) => return state,
        }
    }
    loop {
        match operation_effects::send(action, &body, &record.id, action.timeout).await {
            // A gateway or proxy in front of the connector answering 502, 503
            // or 504 does not prove the connector did not act: the request may
            // have been forwarded before the proxy gave up. It is recovered
            // like a lost answer, never recorded as a definite failure.
            SendOutcome::Answered { status, .. } if is_gateway_failure(status) => {
                let reason = format!(
                    "the receiver answered {status}, which does not show whether the call \
                     reached the connector"
                );
                match recover(record, action, attempts, reason).await {
                    Recovery::Resend => attempts += 1,
                    Recovery::Done(state) => return state,
                }
            }
            SendOutcome::Answered {
                status,
                body: answer,
            } => {
                let response = match answer {
                    Ok(value) => value,
                    Err(reason) => Value::String(reason),
                };
                let ok = (200..300).contains(&status) && !tool_reported_failure(&response);
                let outcome = if ok {
                    "effect_performed"
                } else {
                    "execution_failed"
                };
                let receipt = receipt(record, outcome, Some(status), response, attempts);
                return if ok {
                    ExecutionState::Executed { receipt }
                } else {
                    ExecutionState::Failed {
                        receipt,
                        retryable: false,
                    }
                };
            }
            SendOutcome::NotSent(reason) => {
                return ExecutionState::Failed {
                    receipt: receipt(
                        record,
                        "dispatch_failed",
                        None,
                        Value::String(reason),
                        attempts,
                    ),
                    retryable: true,
                };
            }
            SendOutcome::Ambiguous(reason) => match recover(record, action, attempts, reason).await
            {
                Recovery::Resend => attempts += 1,
                Recovery::Done(state) => return state,
            },
        }
    }
}

/// The directory, inside the connector proposal directory, that holds the
/// stdio executor's run directories.
const STDIO_CALLS_DIR_NAME: &str = "calls";

/// The run directory of one stdio attempt: a fresh owner-only directory
/// `<connector proposal directory>/calls/<uuid>` (`base` is its `calls/`),
/// holding the plan, the sandbox's home and temporary directory and the
/// server's stderr.
///
/// It is inside the connector proposal directory because every sandbox hides
/// that directory (`ah_domain_types::agent_harbor_state`), and every launcher
/// creates it before any sandbox starts: no session can read the plan or the
/// connector's stderr, or rewrite the plan between the moment this server
/// writes it and the moment its `ah extensions connector-call` reads it, or
/// plant files in the connector's home. Not the session's workspace or the
/// Agent Harbor home, which a session can reach. The call's own sandbox hides
/// the directory too, and carries the run directory, its only writable mount,
/// across that cover.
///
/// Unix only, like its one caller, `stdio_attempt`'s sandboxed body.
#[cfg(unix)]
fn stdio_run_dir(base: &FsPath) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let dir = base.join(uuid::Uuid::new_v4().to_string());
    std::fs::DirBuilder::new().mode(0o700).recursive(true).create(base)?;
    std::fs::set_permissions(base, std::fs::Permissions::from_mode(0o700))?;
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// The command that starts one attempt's connector server: this server's own
/// `ah` (`ah_core::agent_executor::ah_full_path`), running
/// `ah extensions connector-call --plan <run dir>/plan.json`, without the
/// server's secrets in its environment, and with the vault passphrase on the
/// launch-secrets descriptor when the plan binds a credential
/// (`ah_proc_contain::launch_secrets`). The returned descriptor must be kept
/// until the command has been spawned.
#[cfg(unix)]
fn connector_call_command(
    plan: &ApprovedCallPlan,
    plan_file: &FsPath,
    run_dir: &FsPath,
) -> Result<(std::process::Command, Option<std::os::fd::OwnedFd>), String> {
    use ah_proc_contain::launch_secrets::{self, LaunchSecretNeeds, LaunchSecrets};
    let ah = ah_core::agent_executor::ah_full_path()
        .map_err(|why| format!("this server's `ah` cannot be found: {why}"))?;
    let mut command = std::process::Command::new(ah);
    command
        .args(["extensions", "connector-call", "--plan"])
        .arg(plan_file)
        .current_dir(run_dir);
    ah_proc_contain::server_secrets::scrub_std(&mut command);
    let secrets = LaunchSecrets::from_server_environment(LaunchSecretNeeds {
        vault_passphrase: !plan.credentials.is_empty(),
        platform_token: false,
        shield: false,
    });
    let descriptor = if secrets.is_empty() {
        None
    } else {
        let read = launch_secrets::open_descriptor(&secrets)
            .map_err(|err| format!("the vault passphrase could not be handed over: {err}"))?;
        launch_secrets::attach_descriptor(&mut command, &read);
        Some(read)
    };
    Ok((command, descriptor))
}

/// One attempt of a stdio call: a fresh run directory and plan, the server's
/// `ah extensions connector-call` (which starts the new sandbox and the
/// call's broker), and the MCP exchange
/// ([`operation_effects::call_stdio_connector`]). The run directory is removed
/// when the attempt ends.
async fn stdio_attempt(record: &ProposalRecord, target: &StdioTarget) -> StdioCallOutcome {
    // Fail closed before anything is started (platform TPWI connector hosts
    // rule 9 and decision 22; DSC M8 D7): a session under a third-party grant
    // binds only through the connector broker service, which does not exist
    // yet, and the launcher broker is never its fallback; a session with no
    // record is refused on a server under a third-party grant. No run
    // directory, no `ah extensions connector-call`, no connector server.
    if let Some(refusal) = target.plan.session.launcher_broker_refusal(&target.plan.connector) {
        tracing::warn!(
            proposal_id = %record.id,
            connector = %record.extension,
            refusal = refusal.id,
            "an approved call was refused before anything was sent"
        );
        return StdioCallOutcome::NotSent(refusal.to_string());
    }
    #[cfg(unix)]
    {
        let run_dir = match stdio_run_dir(&target.calls_dir) {
            Ok(dir) => dir,
            Err(err) => {
                return StdioCallOutcome::NotSent(format!(
                    "the approved call's run directory could not be created: {err}"
                ));
            }
        };
        let outcome = async {
            let plan_file = run_dir.join("plan.json");
            let plan = serde_json::to_vec_pretty(&target.plan)
                .map_err(|err| format!("the call's plan could not be encoded: {err}"))?;
            std::fs::write(&plan_file, plan)
                .map_err(|err| format!("the call's plan could not be written: {err}"))?;
            let stderr = std::fs::File::create(run_dir.join("stderr.log"))
                .map(std::process::Stdio::from)
                .unwrap_or_else(|_| std::process::Stdio::null());
            let (command, descriptor) = connector_call_command(&target.plan, &plan_file, &run_dir)?;
            // A wrapped upstream server knows only the vendor's own tool names.
            let tool = target.plan.upstream_tool(&record.tool)?;
            let call = approved_call::tool_call_request(&record.id, tool, &record.arguments);
            let outcome = operation_effects::call_stdio_connector(
                command,
                stderr,
                &call,
                STDIO_START_TIMEOUT,
                STDIO_ANSWER_TIMEOUT,
            )
            .await;
            drop(descriptor);
            Ok::<_, String>(outcome)
        }
        .await
        .unwrap_or_else(StdioCallOutcome::NotSent);
        if !matches!(outcome, StdioCallOutcome::Answered { .. }) {
            let log = std::fs::read_to_string(run_dir.join("stderr.log")).unwrap_or_default();
            let tail: String =
                log.chars().rev().take(4000).collect::<Vec<_>>().into_iter().rev().collect();
            tracing::warn!(
                proposal_id = %record.id,
                connector = %record.extension,
                outcome = ?outcome,
                stderr_tail = %tail,
                "an approved call's connector server gave no answer"
            );
        }
        if let Err(err) = std::fs::remove_dir_all(&run_dir) {
            tracing::warn!(dir = %run_dir.display(), error = %err, "could not remove an approved call's run directory");
        }
        outcome
    }
    #[cfg(not(unix))]
    {
        let _ = (record, target);
        StdioCallOutcome::NotSent(
            "the approved-call executor runs a connector only in a Linux sandbox".to_string(),
        )
    }
}

/// Run the held call against the connector's stdio server and classify what
/// came back (`specs/Department-SaaS-Connectors.md` § "Approval Proposals",
/// "The stdio executor").
///
/// A stdio server has no reconciliation lookup, so a lost answer is re-sent
/// (in a new sandbox, under the same key, up to [`MAX_SEND_ATTEMPTS`] sends)
/// only when the tool's rule declares the server idempotent; otherwise it is
/// [`ExecutionState::Ambiguous`] and **nothing is sent**. `may_have_sent` is
/// true when an earlier claim may already have reached the server; the call
/// is then sent only to an idempotent server.
async fn perform_stdio(
    record: &ProposalRecord,
    target: &StdioTarget,
    mut attempts: u32,
    may_have_sent: bool,
) -> ExecutionState {
    let ambiguous = |reason: String, attempts: u32| ExecutionState::Ambiguous {
        since: proposal::rfc3339(Utc::now()),
        reason,
        attempts,
    };
    let may_resend = |attempts: u32| target.idempotent && attempts < MAX_SEND_ATTEMPTS;
    if may_have_sent && !may_resend(attempts) {
        return ambiguous(
            "an earlier attempt may have reached the connector's server, which does not declare \
             this call idempotent, so it is not sent again"
                .to_string(),
            attempts,
        );
    }
    loop {
        match stdio_attempt(record, target).await {
            StdioCallOutcome::Answered { response } => {
                let ok = !tool_reported_failure(&response);
                let outcome = if ok {
                    "effect_performed"
                } else {
                    "execution_failed"
                };
                let receipt = receipt(record, outcome, None, response, attempts);
                return if ok {
                    ExecutionState::Executed { receipt }
                } else {
                    ExecutionState::Failed {
                        receipt,
                        retryable: false,
                    }
                };
            }
            StdioCallOutcome::NotSent(reason) => {
                return ExecutionState::Failed {
                    receipt: receipt(
                        record,
                        "dispatch_failed",
                        None,
                        Value::String(reason),
                        attempts,
                    ),
                    retryable: true,
                };
            }
            StdioCallOutcome::Ambiguous(reason) => {
                if may_resend(attempts) {
                    attempts += 1;
                    continue;
                }
                return ambiguous(reason, attempts);
            }
        }
    }
}

fn require_note(verdict: Verdict, note: Option<&str>) -> ServerResult<()> {
    if verdict == Verdict::Reject && note.is_none_or(|note| note.trim().is_empty()) {
        return Err(ServerError::BadRequest(
            "rejecting a proposal needs a reason (`note`)".to_string(),
        ));
    }
    Ok(())
}

async fn decide(
    state: AppState,
    tenant: TenantContext,
    principal: RequestPrincipal,
    headers: HeaderMap,
    id: String,
    verdict: Verdict,
    note: Option<String>,
) -> ServerResult<Json<Proposal>> {
    ensure_supported(&state)?;
    require_note(verdict, note.as_deref())?;
    let credential_dir = open_credential_dir(&state)?;
    let store = proposal_store(&state, &tenant);

    // The record names the workspace whose org context decides who may act.
    let known = store.get(&id).await.map_err(store_error)?;
    let org = org_context(&state, &tenant, &known.workspace_root).await?;
    // Operator decision Q: the person's GUI token, or the WebUI's cookie from
    // the WebUI's own page, also proves the local owner (checked here, not
    // only by the data-auth middleware, so that a handler called without it
    // still refuses a forged credential).
    let ui_credential = crate::data_auth::proposal_decision_ui_credential(&state, &headers);
    let presents_webui_cookie = crate::data_auth::presents_only_webui_session_cookie(&headers);
    let holds_approver_token =
        blocking(move || presents_approver_token(&headers, &credential_dir)).await?;
    let (approver, org, decided_with) = approver_for(
        &state.db,
        &principal,
        &tenant,
        org,
        owner_credential(holds_approver_token, ui_credential.as_ref()),
        presents_webui_cookie,
    )
    .await?;

    // An approval with nothing registered to run it would approve into the
    // void: refuse before anything is claimed.
    // A proposal whose effect already happened is refused by the claim below
    // (`409`), whether or not its action is still registered.
    let needs_action = match (&known.status, &known.execution) {
        (proposal::ProposalStatus::Pending, _) => true,
        (proposal::ProposalStatus::Approved, ExecutionState::Executed { .. }) => false,
        (proposal::ProposalStatus::Approved, _) => true,
        (proposal::ProposalStatus::Rejected, _) => false,
    };
    // The policy is consulted again before an approval takes effect
    // (decision O, "The server re-selects [...] before a decision"; APR-AREQ10:
    // "A pending request whose capability becomes `denied` is rejected"), with
    // the rule re-read from this server's own store. A rejection is never
    // checked: a person may always reject.
    let rule = if verdict == Verdict::Approve && needs_action {
        Some(write_gated_rule(&known)?)
    } else {
        None
    };
    let denial = match (&rule, known.status) {
        (Some(rule), proposal::ProposalStatus::Pending) => {
            Box::pin(current_denial(
                &state,
                &tenant,
                known.session_id.as_deref(),
                &known.extension,
                rule,
                &known.arguments,
            ))
            .await?
        }
        _ => None,
    };
    let target = if verdict == Verdict::Approve && needs_action && denial.is_none() {
        Some(execution_target(&state, &tenant, &known).await?)
    } else {
        None
    };
    // The claim is held at least as long as this executor can take to finish.
    let lease = target
        .as_ref()
        .map_or(proposal::EXECUTION_CLAIM_LEASE_SECONDS, claim_lease_seconds);
    // This decider loaded the proposal pending with a capability the policy
    // denies, so it resolved no execution target (see below).
    let saw_pending_denied = denial.is_some();

    // The one compare-and-swap transition: authorize, then decide (or resume),
    // so of two concurrent decisions exactly one is written and the other is
    // re-applied to what it wrote (and finds the proposal decided).
    let now = Utc::now();
    let claim = store
        .update(&id, |record| -> Result<Claim, Refusal> {
            match (record.status, verdict) {
                (proposal::ProposalStatus::Pending, _) => {
                    let authorized = proposal::authorize_decision(&org, &approver, record, verdict);
                    // A decider who may decide the proposal (an amount over
                    // their envelope included: the call is not escalated to
                    // someone who could approve it, since nobody can) but
                    // whose approval the policy now denies: the policy
                    // rejects it, recorded as the policy's decision with
                    // APR-AREQ10's note, and nothing runs.
                    if let Some(denial) = &denial {
                        if matches!(
                            authorized,
                            Ok(()) | Err(DecisionError::SpendEnvelopeExceeded { .. })
                        ) {
                            let policy = Approver {
                                subject: denial.subject(),
                                person: None,
                            };
                            record
                                .decide(&policy, Verdict::Reject, Some(&denial.note()), now, lease)
                                .map_err(Refusal::Decision)?;
                            return Ok(Claim::RejectedByPolicy(record.clone()));
                        }
                    }
                    match authorized {
                        Ok(()) => {}
                        Err(error @ DecisionError::SpendEnvelopeExceeded { .. }) => {
                            // Not approved: escalated, and the attempt kept.
                            let mut escalation_index = None;
                            let mut notices = Vec::new();
                            if let Some((entry, escalation_notices)) =
                                proposal::escalation_for(&org, record, &approver, &error, now)
                            {
                                let known = record.escalations.iter().any(|e| {
                                    e.from_person == entry.from_person
                                        && e.from_subject == entry.from_subject
                                        && e.to_role == entry.to_role
                                });
                                if !known {
                                    record.escalations.push(entry);
                                    escalation_index = Some(record.escalations.len() - 1);
                                }
                                notices = escalation_notices;
                            }
                            return Ok(Claim::Escalated {
                                error,
                                record: record.clone(),
                                notices,
                                escalation_index,
                            });
                        }
                        Err(error) => return Err(Refusal::Decision(error)),
                    }
                    record
                        .decide(&approver, verdict, note.as_deref(), now, lease)
                        .map_err(Refusal::Decision)?;
                    if let Some(decision) = record.decision.as_mut() {
                        decision.credential = decided_with.map(str::to_string);
                    }
                    Ok(match verdict {
                        Verdict::Approve => Claim::Approved(record.clone()),
                        Verdict::Reject => Claim::Rejected(record.clone()),
                    })
                }
                (proposal::ProposalStatus::Approved, Verdict::Approve) => {
                    // This decider saw the proposal pending, with a capability
                    // the policy denies, so no execution target was resolved;
                    // a concurrent decision approved it meanwhile. Refused
                    // before anything is claimed: a claim with no target
                    // would sit unsent until its lease lapsed, and then read
                    // as a call that may have reached the receiver.
                    if saw_pending_denied {
                        return Err(Refusal::Decision(DecisionError::AlreadyDecided {
                            id: record.id.clone(),
                            status: record.status.as_str(),
                        }));
                    }
                    // A retry of an unfinished effect: the same
                    // authorization, then a new claim (refused once the
                    // effect happened, or while another claim is live).
                    proposal::authorize_decision(&org, &approver, record, verdict)
                        .map_err(Refusal::Decision)?;
                    let prior = record.execution.clone();
                    record.begin_execution(now, lease).map_err(Refusal::Claim)?;
                    Ok(Claim::Resumed {
                        record: record.clone(),
                        prior,
                    })
                }
                (status, _) => Err(Refusal::Decision(DecisionError::AlreadyDecided {
                    id: record.id.clone(),
                    status: status.as_str(),
                })),
            }
        })
        .await
        .map_err(store_error)?
        .map_err(ServerError::from)?;

    match claim {
        Claim::Escalated {
            error,
            record,
            notices,
            escalation_index,
        } => {
            if let Some(index) = escalation_index {
                append_to_artifact(&record, artifact::render_escalation(&record, index)).await;
            }
            let published = publish_notices(&state, &tenant, notices).await;
            tracing::info!(
                proposal_id = %record.id,
                escalated_notices = published,
                "an approval over the approver's spend envelope was refused and escalated"
            );
            Err(ServerError::Forbidden(error.to_string()))
        }
        Claim::Rejected(record) => {
            if let Some(decision) = &record.decision {
                append_to_artifact(&record, artifact::render_decision(&record, decision)).await;
            }
            Ok(Json(to_wire(&record)))
        }
        Claim::RejectedByPolicy(record) => {
            let denial = denial.ok_or_else(|| {
                ServerError::Internal(
                    "a policy rejection was recorded without a denial".to_string(),
                )
            })?;
            if let Some(decision) = &record.decision {
                append_to_artifact(&record, artifact::render_decision(&record, decision)).await;
            }
            tracing::info!(
                target: "ah_audit",
                event = "connector_proposal_rejected_by_policy",
                proposal_id = %record.id,
                tool = %record.tool,
                // The person whose approval did not take effect: the record's
                // `decision` holds the policy's rejection instead.
                would_be_approver = %approver.subject,
                would_be_person = approver.person.as_deref().unwrap_or(""),
                credential = decided_with.unwrap_or(""),
                capability = %denial.capability,
                key = %denial.key,
                policy_revision = denial.revision,
                "an approval did not take effect: the capability policy denies the call, so the \
                 proposal was rejected and nothing was sent"
            );
            Err(denial.error(format!(
                "{tool} was not approved: {why}; the proposal was rejected with the note \
                 \"{note}\", and nothing was sent",
                tool = denial.tool,
                why = denial.why(),
                note = denial.note(),
            )))
        }
        claim @ (Claim::Approved(_) | Claim::Resumed { .. }) => {
            let (record, may_have_sent) = match claim {
                Claim::Approved(record) => (record, false),
                Claim::Resumed { record, prior } => (
                    record,
                    // A claim that lapsed or an answer that was lost may have
                    // reached the receiver; a send that never left did not.
                    matches!(
                        prior,
                        ExecutionState::Executing { .. } | ExecutionState::Ambiguous { .. }
                    ),
                ),
                _ => unreachable!("matched above"),
            };
            let target = target.ok_or_else(|| {
                ServerError::Internal(
                    "an approval was claimed without an execution target".to_string(),
                )
            })?;
            let (attempts, first_claim, token) = match &record.execution {
                ExecutionState::Executing {
                    attempts, claim, ..
                } => (*attempts, *attempts == 1, claim.clone()),
                _ => {
                    return Err(ServerError::Internal(
                        "an approval was claimed without an execution claim".to_string(),
                    ));
                }
            };
            // The last server-side point before the call is sent (the
            // integration action, or the connector's stdio server, which this
            // server's own `ah extensions connector-call` starts and which
            // cannot reach the policy): the policy is consulted again, so a
            // tightening since the approval sends nothing (APR-AREQ10: "A
            // tightening applies to every step not yet run").
            let rule = rule.ok_or_else(|| {
                ServerError::Internal("an approval was claimed without its rule".to_string())
            })?;
            let rechecked = Box::pin(current_denial(
                &state,
                &tenant,
                record.session_id.as_deref(),
                &record.extension,
                &rule,
                &record.arguments,
            ))
            .await;
            // A call no claim has sent is a step not yet run, so APR-AREQ10
            // ("Held steps") rejects it: "if it is `denied`, it is rejected
            // with the note 'denied by policy, revision N' [...] Nothing is
            // sent". The approval no longer stands. `may_have_sent` reads only
            // the state this claim replaced, which a later attempt may have
            // overwritten (an idempotent re-send that never connected ends
            // `failed` after an `ambiguous` or lapsed claim), so every earlier
            // claim in the effect log is consulted too
            // ([`an_earlier_claim_may_have_sent`]).
            let may_have_sent = match &rechecked {
                Ok(Some(_)) if !may_have_sent => {
                    an_earlier_claim_may_have_sent(&store, &id, &token).await
                }
                _ => may_have_sent,
            };
            if let (Ok(Some(denial)), false) = (&rechecked, may_have_sent) {
                let policy = Approver {
                    subject: denial.subject(),
                    person: None,
                };
                let rejected = store
                    .reject_unsent(&id, &token, &policy, &denial.note())
                    .await
                    .map_err(store_error)?
                    .map_err(|refused| ServerError::Conflict(refused.to_string()))?;
                // The artifact shows the person's approval (written once, by
                // its first claim) and then the policy's rejection.
                let mut sections = String::new();
                if let (true, Some(decision)) = (first_claim, &record.decision) {
                    sections.push_str(&artifact::render_decision(&record, decision));
                }
                if let Some(decision) = &rejected.decision {
                    sections.push_str(&artifact::render_decision(&rejected, decision));
                }
                append_to_artifact(&rejected, sections).await;
                tracing::info!(
                    target: "ah_audit",
                    event = "connector_approved_call_rejected_by_policy",
                    proposal_id = %record.id,
                    tool = %record.tool,
                    // The person's approval the rejection replaces in the
                    // record's single `decision`.
                    approved_by = record.decision.as_ref().map_or("", |d| d.subject.as_str()),
                    capability = %denial.capability,
                    key = %denial.key,
                    policy_revision = denial.revision,
                    "an approved connector call was not sent: the capability policy now denies \
                     it, so the proposal was rejected"
                );
                return Err(denial.error(format!(
                    "{tool} was not run: {why}; nothing was sent, and the approved proposal was \
                     rejected with the note \"{note}\"",
                    tool = denial.tool,
                    why = denial.why(),
                    note = denial.note(),
                )));
            }
            let mut refusal = None;
            // The effect first: the proposal store, not the workspace
            // artifact, is authoritative, so nothing the agent can do to its
            // artifact may delay or fail the call an approver approved.
            let finished = match rechecked {
                // An earlier claim may have sent the call, so it is not a
                // step "not yet run": it stays `ambiguous`, saying why it is
                // not sent again, and is never re-sent.
                Ok(Some(denial)) => {
                    tracing::info!(
                        target: "ah_audit",
                        event = "connector_approved_call_denied",
                        proposal_id = %record.id,
                        tool = %record.tool,
                        capability = %denial.capability,
                        key = %denial.key,
                        policy_revision = denial.revision,
                        "an approved connector call that may already have been sent was not \
                         sent again: the capability policy now denies it"
                    );
                    let not_run = not_sent(
                        &record,
                        format!("not sent again: {}", denial.why()),
                        attempts,
                        true,
                    );
                    refusal = Some(denial.error(format!(
                        "{tool} was not sent again: {why}; an earlier attempt may have reached \
                         the receiver, so its outcome stays ambiguous",
                        tool = denial.tool,
                        why = denial.why(),
                    )));
                    not_run
                }
                Ok(None) => match &target {
                    ExecutionTarget::Action(action) => {
                        perform(&record, action, attempts, may_have_sent).await
                    }
                    ExecutionTarget::Stdio(stdio) => {
                        perform_stdio(&record, stdio, attempts, may_have_sent).await
                    }
                },
                // The policy cannot be read, or the call's capability is not
                // in the registry (its connector changed while the call was
                // judged): nothing is sent (fail closed), and approving again
                // retries once it can be judged. The note says which.
                Err(error) => {
                    let why = match &error {
                        ServerError::UnprocessableEntity(message) => {
                            format!("not run: the call could not be judged: {message}")
                        }
                        other => {
                            format!("not run: the capability policy could not be read: {other}")
                        }
                    };
                    let not_run = not_sent(&record, why, attempts, may_have_sent);
                    refusal = Some(error);
                    not_run
                }
            };
            let recorded = store
                .record_execution(&id, &token, finished.clone())
                .await
                .map_err(store_error)?;
            let recorded = match recorded {
                Ok(recorded) => recorded,
                Err(stale) => {
                    // This executor outlived its claim's lease and a later
                    // approval took the effect over; what that claim records
                    // stands. This outcome is kept, superseded, in the
                    // claim's own effect-log entry, and logged.
                    tracing::warn!(
                        proposal_id = %id,
                        outcome = ?finished,
                        "an execution outcome arrived after its claim was taken over; it is kept \
                         in the effect log as superseded and does not change the proposal"
                    );
                    return Err(ServerError::Conflict(stale.to_string()));
                }
            };
            // Then the human-readable view, bounded: an artifact that cannot
            // be appended to (replaced by a FIFO, a link, or removed) is logged.
            let mut sections = String::new();
            if let (true, Some(decision)) = (first_claim, &recorded.decision) {
                // The decision section is written once, by its first claim.
                sections.push_str(&artifact::render_decision(&recorded, decision));
            }
            if let Some(receipt) = recorded.receipt() {
                sections.push_str(&artifact::render_receipt(receipt));
            }
            if !sections.is_empty() {
                append_to_artifact(&recorded, sections).await;
            }
            match refusal {
                Some(refusal) => Err(refusal),
                None => Ok(Json(to_wire(&recorded))),
            }
        }
    }
}

/// How long an appended section may take before the decision is answered
/// without it.
const ARTIFACT_APPEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The claim lease for an effect sent through `action`: the executor's
/// worst-case time to finish ([`perform`]: up to [`MAX_SEND_ATTEMPTS`] sends,
/// a reconciliation lookup after each, and one before the first when an
/// earlier claim may have sent), each bounded by the action's timeout, plus a
/// margin. A claim younger than this is never taken over.
///
/// For the stdio executor ([`perform_stdio`]) a step is one attempt: its start
/// wait and its answer wait, up to [`MAX_SEND_ATTEMPTS`] of them (there is no
/// lookup).
fn claim_lease_seconds(target: &ExecutionTarget) -> i64 {
    const MARGIN_SECONDS: i64 = 60;
    let seconds = |timeout: std::time::Duration| {
        i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX / 16) + 1
    };
    let (per_step, steps) = match target {
        ExecutionTarget::Action(action) => (
            seconds(action.timeout),
            2 * i64::from(MAX_SEND_ATTEMPTS) + 1,
        ),
        ExecutionTarget::Stdio(_) => (
            seconds(STDIO_START_TIMEOUT) + seconds(STDIO_ANSWER_TIMEOUT),
            i64::from(MAX_SEND_ATTEMPTS),
        ),
    };
    per_step
        .saturating_mul(steps)
        .saturating_add(MARGIN_SECONDS)
        .max(proposal::EXECUTION_CLAIM_LEASE_SECONDS)
}

/// Append a section to the proposal artifact. The proposal store is
/// authoritative, so an artifact that cannot be appended to (the agent
/// replaced or removed it) is logged, not an error: the decision and the
/// effect stand. The append is
/// bounded ([`ARTIFACT_APPEND_TIMEOUT`]): it opens without blocking on a FIFO
/// ([`artifact::append_section`]), and a filesystem that stalls anyway cannot
/// hold the answer back.
async fn append_to_artifact(record: &ProposalRecord, section: String) {
    let record = record.clone();
    let id = record.id.clone();
    let append = blocking(move || artifact::append_section(&record, &section));
    match tokio::time::timeout(ARTIFACT_APPEND_TIMEOUT, append).await {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(err))) => {
            tracing::warn!(proposal_id = %id, error = %err, "could not append to the proposal artifact");
        }
        Ok(Err(err)) => {
            tracing::warn!(proposal_id = %id, error = %err, "appending to the proposal artifact failed");
        }
        Err(_) => {
            tracing::warn!(proposal_id = %id, "appending to the proposal artifact timed out");
        }
    }
}

/// Approve a proposal and execute its held call, once.
#[utoipa::path(
    post,
    path = "/api/v1/proposals/{id}/approve",
    params(("id" = String, Path, description = "The proposal id (`prop_<ULID>`)")),
    request_body = DecideProposalRequest,
    responses(
        (status = 200, description = "The proposal after the decision; `execution` says whether the effect ran", body = Proposal),
        (status = 403, description = "The caller may not approve it, or the amount exceeds their spend envelope (escalated), or the capability policy now denies the call (problem type `capability-denied`, naming the capability, the key and the policy revision in `errors`): nothing is sent, and the proposal is rejected by the policy with the note `denied by policy, revision N`, unless an earlier attempt may have sent the call, which then stays `ambiguous`"),
        (status = 404, description = "No such proposal"),
        (status = 409, description = "Already decided, executed or being executed"),
        (status = 422, description = "No integration action is registered for the tool, and its connector declares no stdio server this server can start")
    ),
    tag = "proposals"
)]
pub async fn approve_proposal(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<DecideProposalRequest>>,
) -> ServerResult<Json<Proposal>> {
    let note = body.and_then(|Json(body)| body.note);
    decide(
        state,
        tenant_ctx,
        principal,
        headers,
        id,
        Verdict::Approve,
        note,
    )
    .await
}

/// Reject a proposal; it will never run.
#[utoipa::path(
    post,
    path = "/api/v1/proposals/{id}/reject",
    params(("id" = String, Path, description = "The proposal id (`prop_<ULID>`)")),
    request_body = DecideProposalRequest,
    responses(
        (status = 200, description = "The rejected proposal", body = Proposal),
        (status = 400, description = "A rejection needs a reason"),
        (status = 403, description = "The caller may not decide it"),
        (status = 404, description = "No such proposal"),
        (status = 409, description = "Already decided")
    ),
    tag = "proposals"
)]
pub async fn reject_proposal(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<DecideProposalRequest>>,
) -> ServerResult<Json<Proposal>> {
    let note = body.and_then(|Json(body)| body.note);
    decide(
        state,
        tenant_ctx,
        principal,
        headers,
        id,
        Verdict::Reject,
        note,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An approved call's sandbox takes no hidden and no overlaid place, so the
    /// call of a session that names one is refused in either mode, naming the
    /// setting. Control: without a list the session's profile is applied.
    #[test]
    fn an_approved_call_of_a_session_with_a_path_list_is_refused() {
        for mode in ["static", "dynamic"] {
            let config = |sandbox: Value| -> ah_rest_api_contract::SandboxConfig {
                serde_json::from_value(sandbox).expect("a sandbox")
            };
            for key in ["blacklist-paths", "overlay-paths"] {
                let sandbox = config(json!({ "mode": mode, key: ["/srv/place"] }));
                let Err(why) = approved_call_sandbox(&sandbox) else {
                    panic!("{key}: the call was not refused");
                };
                assert!(
                    why.contains(&format!("sandbox.{key} names \"/srv/place\"")),
                    "{key}: {why}"
                );
            }
            let applied =
                approved_call_sandbox(&config(json!({ "mode": mode, "containers": true })))
                    .expect("the control");
            assert_eq!(applied.static_mode, mode == "static");
            assert!(applied.allow_containers);
        }
    }
}
