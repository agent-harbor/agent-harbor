// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit records of the login mailboxes (`specs/Email-Login-Link-Forwarding.md`
//! § "Production Login-Mailbox Entry Point", "Audit"; Inbound Email M3B).
//!
//! Two kinds of rows go to `audit_events`, both under the **owner's** tenant
//! (unlike dispatch records, which have no tenant to attribute):
//!
//! | `event_type`                 | Written by                                   | `operation` / `reason`                                    |
//! | ---------------------------- | -------------------------------------------- | --------------------------------------------------------- |
//! | [`INBOUND_LOGIN_MAILBOX_EVENT`] | every `/api/v1/login-mailboxes` operation | `register`, `rotate`, `unregister`, `open`, `superseded`, `close`, `take` / `ok`, `empty`, `gone`, `refused:<code>`, `unavailable`, `key_mismatch`, `forbidden` |
//! | [`EMAIL_LOGIN_LINK_CONSUMED_EVENT`] | [`DbEmailLinkAuditSink`], for every link `EmailLinkAuthenticator` consumes | `consume` / `ok` |
//!
//! The details hold metadata only — the account name, the mailbox id, the
//! slug, the profile, the nonce, the expiry and the sender domain. No field
//! can carry a token, an address, a subject, a body, a link or a code: the
//! detail types below have none, and [`ah_credentials::EmailLinkAuditEvent`]
//! is secret-free by construction.
//!
//! A failed audit write is logged (without details) and does not fail the
//! operation, as for dispatch records.

use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::Serialize;

use ah_credentials::email_link::{EmailLinkAuditEvent, EmailLinkAuditSink};
use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, Database, FsOperation, TenantContext,
};

/// The `event_type` of login-mailbox operation records.
pub const INBOUND_LOGIN_MAILBOX_EVENT: &str = "inbound_login_mailbox";

/// The `event_type` of consumed-link records ([`EmailLinkAuditEvent::action`]).
pub const EMAIL_LOGIN_LINK_CONSUMED_EVENT: &str = "email_login_link_consumed";

/// The `path` of every row this module writes.
const AUDIT_PATH: &str = "login-mailboxes";

/// The metadata of one login-mailbox operation (`details` of its row).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginMailboxAuditDetails {
    /// The registry account name.
    pub account: String,
    /// The mailbox id, when the mailbox exists (or existed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox_id: Option<String>,
    /// The slug of the address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// The sender profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The pending login's nonce.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// When the pending login's window ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    /// The authenticated sender domain of a taken mail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_domain: Option<String>,
    /// Why a pending login was opened (`login` or `probe`; Tier 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// The channel state after an activation (Tier 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_state: Option<String>,
}

/// Writes login-mailbox operation records to the audit log of a database.
#[derive(Clone)]
pub struct LoginMailboxAudit {
    db: Arc<Database>,
}

impl std::fmt::Debug for LoginMailboxAudit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginMailboxAudit").finish_non_exhaustive()
    }
}

/// Write one row; a failure is logged and swallowed (module documentation).
async fn write_row(
    db: &Database,
    tenant: &TenantContext,
    event_type: &str,
    operation: &str,
    outcome: &str,
    details: serde_json::Value,
) {
    let params = CreateAuditEventParams {
        session_id: None,
        timestamp: Utc::now().timestamp(),
        event_type: AuditEventType::Other(event_type.to_string()),
        path: AUDIT_PATH.to_string(),
        operation: FsOperation::Other(operation.to_string()),
        pid: 0,
        allowed: outcome == "ok",
        reason: Some(outcome.to_string()),
        details: Some(details),
    };
    if let Err(error) = AuditEventStore::new(db.pool(), tenant).create(&params).await {
        tracing::warn!(
            error = %error,
            event_type,
            operation,
            "login mailboxes: could not write an audit record"
        );
    }
}

impl LoginMailboxAudit {
    /// An audit writer over `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Record `operation` with `outcome` under the owner's `tenant`.
    pub async fn record(
        &self,
        tenant: &TenantContext,
        operation: &str,
        outcome: &str,
        details: &LoginMailboxAuditDetails,
    ) {
        let details = match serde_json::to_value(details) {
            Ok(details) => details,
            Err(error) => {
                tracing::warn!(error = %error, "login mailboxes: could not serialize an audit record");
                return;
            }
        };
        write_row(
            &self.db,
            tenant,
            INBOUND_LOGIN_MAILBOX_EVENT,
            operation,
            outcome,
            details,
        )
        .await;
    }
}

/// The production [`EmailLinkAuditSink`]: consumed-link events written to
/// `audit_events` under the owner's tenant.
///
/// [`EmailLinkAuditSink::record`] is synchronous (the authenticator calls it
/// between taking the mail and returning the link), so the sink collects the
/// events and [`Self::flush`] writes them; the take handler flushes before it
/// answers, so a consumed link is audited before the link leaves the server.
pub struct DbEmailLinkAuditSink {
    db: Arc<Database>,
    tenant: TenantContext,
    pending: Mutex<Vec<EmailLinkAuditEvent>>,
}

impl std::fmt::Debug for DbEmailLinkAuditSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbEmailLinkAuditSink").finish_non_exhaustive()
    }
}

impl DbEmailLinkAuditSink {
    /// A sink writing under `tenant` to the audit log of `db`.
    pub fn new(db: Arc<Database>, tenant: TenantContext) -> Self {
        Self {
            db,
            tenant,
            pending: Mutex::new(Vec::new()),
        }
    }

    /// Write every collected event. Returns how many were collected.
    pub async fn flush(&self) -> usize {
        let events =
            std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner));
        for event in &events {
            match serde_json::to_value(event) {
                Ok(details) => {
                    write_row(
                        &self.db,
                        &self.tenant,
                        EMAIL_LOGIN_LINK_CONSUMED_EVENT,
                        "consume",
                        "ok",
                        details,
                    )
                    .await;
                }
                Err(error) => {
                    tracing::warn!(error = %error, "login mailboxes: could not serialize a consumed-link record");
                }
            }
        }
        events.len()
    }
}

impl EmailLinkAuditSink for DbEmailLinkAuditSink {
    fn record(&self, event: EmailLinkAuditEvent) {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).push(event);
    }
}
