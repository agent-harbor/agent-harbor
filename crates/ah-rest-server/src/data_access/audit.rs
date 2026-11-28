// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit records of data-source access in the hash-chained policy decision log
//! (`specs/Sensitive-Data-Sources.md` § "Audit"; the log is
//! `ah_local_db::policy_decision_log`).
//!
//! Three verbs:
//!
//! - [`VERB_READ`]: every content read through a data endpoint, admitted or
//!   refused. The detail names the principal, the sources, the item ids, the
//!   counts and bytes served, how many secrets were masked, whether masking
//!   was lifted, and the step-up grant used.
//! - [`VERB_STEP_UP`]: every step-up attempt, granted or refused, with the
//!   method.
//! - [`VERB_FACTOR`]: every change to the enrolled step-up factors.
//! - [`VERB_ENDPOINT`]: every connection, statement or call through an
//!   endpoint broker (SDS10), admitted or refused, and the rows and bytes
//!   each exchange returned. The detail names a statement by its shape (its
//!   literals replaced by `?`) and a digest of its text, never by its values,
//!   and never holds a result or the endpoint's credential
//!   ([`EndpointDetail`]).
//!
//! A record carries ids, counts and grant metadata, never content, a query
//! string or a secret. The actor column is the tenant-scoped pseudonym of
//! [`ah_local_db::policy_decision_log::hash_actor`]; the detail names the
//! principal's kind and, for an agent, its session id (a resource, not a
//! person), and for a UI credential a short prefix of the credential's digest,
//! which tells two browser sessions apart without being usable as either.

use ah_local_db::{Database, PolicyDecision, PolicyDecisionLogStore, PolicyDecisionOutcome};
use serde::Serialize;

/// A content read through a data endpoint.
pub const VERB_READ: &str = "data-source.read";
/// A step-up attempt.
pub const VERB_STEP_UP: &str = "data-source.step-up";
/// A change to the enrolled step-up factors.
pub const VERB_FACTOR: &str = "data-source.step-up-factor";
/// A connection, statement or call through an endpoint broker, or the rows
/// and bytes it returned (SDS10).
pub const VERB_ENDPOINT: &str = "data-source.endpoint";
/// A sync of a history adapter's account, started by a human (SDS9).
pub const VERB_SYNC: &str = "data-source.sync";
/// A revealed value copied to the clipboard (SDS27). The detail names the
/// conversation and field and the byte count, never the secret itself.
pub const VERB_CLIPBOARD: &str = "data-source.clipboard-copy";
/// Every verb the data-source audit view lists.
pub const AUDIT_VERBS: &[&str] = &[
    VERB_READ,
    VERB_STEP_UP,
    VERB_FACTOR,
    VERB_ENDPOINT,
    VERB_SYNC,
    VERB_CLIPBOARD,
];

/// The policy version stamped on these records: the data-access policy is
/// configuration, not a versioned organization policy, so the stamp names the
/// record format.
const POLICY_VERSION: &str = "sds6/v1";

/// Item ids recorded per read at most; the count is always exact.
pub const MAX_RECORDED_ITEMS: usize = 200;

/// The principal of an audit record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditPrincipal {
    /// `human-ui`, `agent-session` or `rest-credential`.
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// For a UI credential: the first 8 bytes of its digest, in hex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// For a REST credential on a multi-tenant server: the platform user it
    /// was attributed to. Never serialized into the detail: it reaches the
    /// record only through the tenant-scoped actor pseudonym, so the log
    /// tells a tenant's users apart without naming them.
    #[serde(skip)]
    pub user: Option<String>,
}

impl AuditPrincipal {
    /// The string the actor pseudonym is derived from.
    fn actor(&self) -> String {
        match (&self.session_id, &self.credential, &self.user) {
            (Some(session), _, _) => format!("{}:{session}", self.kind),
            (None, Some(credential), _) => format!("{}:{credential}", self.kind),
            (None, None, Some(user)) => format!("{}:user:{user}", self.kind),
            (None, None, None) => self.kind.to_string(),
        }
    }

    /// The actor pseudonym this principal's records carry in `org_id`'s
    /// chain (`ah_local_db::policy_decision_log::hash_actor`).
    pub fn actor_id_hash(&self, org_id: &str) -> String {
        ah_local_db::policy_decision_log::hash_actor(org_id, &self.actor())
    }
}

/// The step-up grant a read used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditGrant {
    pub method: &'static str,
    /// Unix seconds.
    pub expires_at: i64,
}

/// The detail of a [`VERB_READ`] record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadDetail {
    pub principal: AuditPrincipal,
    pub sources: Vec<String>,
    /// The partition read, when the endpoint names one (none do yet).
    pub partition: Option<String>,
    /// `transcript` or `list`.
    pub read: &'static str,
    pub items: Vec<String>,
    pub item_count: usize,
    pub sessions: u64,
    pub snippets: u64,
    pub bytes: u64,
    /// Secrets replaced by placeholders in the response.
    pub masked: usize,
    pub masking_lifted: bool,
    pub grant: Option<AuditGrant>,
    /// Whether the read was a search (the query itself is never recorded).
    pub search: bool,
}

/// The detail of a [`VERB_STEP_UP`] or [`VERB_FACTOR`] record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepUpDetail {
    pub principal: AuditPrincipal,
    pub method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// For a factor change: `step-up-grant` or `first-factor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<&'static str>,
}

/// What one record decides: its verb, the resource it names, the outcome and
/// the reason code.
#[derive(Debug, Clone, Copy)]
pub struct AuditEntry<'a> {
    pub verb: &'a str,
    pub resource: Option<&'a str>,
    pub outcome: PolicyDecisionOutcome,
    pub reason_code: &'a str,
}

/// Append one record to `org_id`'s chain.
pub async fn append(
    db: &Database,
    org_id: &str,
    principal: &AuditPrincipal,
    entry: AuditEntry<'_>,
    detail: &impl Serialize,
) -> Result<(), String> {
    let detail = serde_json::to_string(detail).map_err(|error| error.to_string())?;
    let decision = PolicyDecision {
        org_id: org_id.to_string(),
        decision_id: uuid::Uuid::new_v4().to_string(),
        request_id: String::new(),
        actor_id_hash: principal.actor_id_hash(org_id),
        executor_id: entry.resource.map(str::to_string),
        verb: entry.verb.to_string(),
        decision: entry.outcome,
        reason_code: entry.reason_code.to_string(),
        policy_version: POLICY_VERSION.to_string(),
        access_epoch: 0,
        trace_id: String::new(),
        decided_at: chrono::Utc::now().timestamp(),
        detail: Some(detail),
    };
    PolicyDecisionLogStore::new(db)
        .append(&decision)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// The detail of a [`VERB_ENDPOINT`] record: the agent session and the
/// broker's event (`ah_endpoint_broker::AuditEvent`: its kind, the source,
/// the protocol, the operation's shape and digest, the approval, the rows
/// and bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointDetail<'a> {
    pub principal: AuditPrincipal,
    #[serde(flatten)]
    pub event: &'a ah_endpoint_broker::AuditEvent,
}

/// The detail of a [`VERB_CLIPBOARD`] record (SDS27): who copied a revealed
/// value from which conversation and field, and how many bytes. **Never the
/// value itself** — the audit log is not a second copy of the secret. The
/// grant that lifted masking is named, so a copy is tied to the step-up that
/// made the value visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardDetail {
    pub principal: AuditPrincipal,
    /// The conversation the value came from.
    pub conversation: String,
    /// Which field was copied (`message`, `source-url`, `title`, …), a label,
    /// never the content.
    pub field: String,
    /// The length in bytes of the value copied; its content is never recorded.
    pub bytes: u64,
    /// Whether a clear-after-timeout was scheduled on this platform.
    pub clear_scheduled: bool,
    pub grant: Option<AuditGrant>,
}

/// The detail of a [`VERB_SYNC`] record: who started the sync of which
/// configured account, and its outcome. The account is named by its
/// configuration name, never by the provider account id its partition holds
/// (the store keeps that id sealed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncDetail {
    pub principal: AuditPrincipal,
    pub account: String,
    pub platform: String,
    pub source: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    pub written: u64,
}
