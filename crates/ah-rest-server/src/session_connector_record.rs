// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's record of each session's trust class, grant marker and frozen
//! connector binding list, and what an approved call reads of it (platform
//! `specs/Third-Party-Web-Integration.md` § "Department SaaS connector hosts
//! through the out-of-uid broker", rules 5 and 9, decisions 21 and 22;
//! `specs/Department-SaaS-Connectors.md` § "The out-of-uid broker for
//! connector hosts (M8)", items 3 and 6; M8 decisions D6 and D7).
//!
//! The record is kept in its own insert-only table
//! (`ah_local_db::SessionConnectorRecordStore`, migration
//! `20261205001000_session_connector_records`) rather than in the session's
//! runtime document: every read-modify-write of a session
//! (`SessionStore::update_session`) rewrites that document from the copy it
//! read, so a record registered between the read and the write would be lost.
//! The table's primary key makes the record immutable: a second registration
//! is refused and nothing updates or deletes it.
//!
//! **Built here (M8 slice E2a):** the record, [`register_session_connector_record`]
//! and [`approved_call_session`], which `handlers::proposals::stdio_target`
//! reads into every approved call's plan. **Not built:** the channel a
//! launcher registers through. Rule 5 requires it to be the launcher's own
//! authenticated channel, never the session's; how a launcher is told apart
//! from the session's processes, which share its uid, awaits an operator
//! decision, so no route calls [`register_session_connector_record`] yet and
//! no session has a record. Until then every session is "unregistered", which
//! decision 22 resolves by where the server runs: refused on a server under a
//! third-party grant, today's behaviour on a trusted-local one.

use ah_extensions::approved_call::{
    ApprovedCallSession, SessionConnectorRecord, SessionTrustClassId,
};
use ah_local_db::{
    Database, RecordInsert, SessionConnectorRecordRow, SessionConnectorRecordStore, TenantContext,
};

/// What [`register_session_connector_record`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// The record was stored.
    Registered,
    /// The session already has a record, which is unchanged: the second
    /// registration is refused (rule 5).
    Refused,
}

/// Store `record` as `session_id`'s connector record in the tenant's
/// organization, unless the session already has one.
///
/// # Errors
///
/// The record cannot be encoded or the database refuses the write.
pub async fn register_session_connector_record(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
    record: &SessionConnectorRecord,
) -> anyhow::Result<Registration> {
    let bindings = serde_json::to_string(&record.frozen_bindings)?;
    let row = SessionConnectorRecordRow {
        session_id: session_id.to_string(),
        org_id: tenant.org_id().as_str().to_string(),
        trust_class: record.trust_class.id().to_string(),
        third_party_grant: record.third_party_grant,
        bindings,
    };
    Ok(
        match SessionConnectorRecordStore::for_database(db).insert(&row).await? {
            RecordInsert::Inserted => Registration::Registered,
            RecordInsert::AlreadyRegistered => Registration::Refused,
        },
    )
}

/// `session_id`'s connector record in the tenant's organization, or `None`
/// when it has none.
///
/// # Errors
///
/// The database cannot be read, or the stored record does not read back (an
/// unknown trust class or a binding list this build cannot parse): the caller
/// refuses rather than reading it as no record, which on a trusted-local
/// server would mean a trusted session.
pub async fn session_connector_record(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
) -> anyhow::Result<Option<SessionConnectorRecord>> {
    let Some(row) = SessionConnectorRecordStore::for_database(db)
        .load(tenant.org_id().as_str(), session_id)
        .await?
    else {
        return Ok(None);
    };
    let trust_class = SessionTrustClassId::from_id(&row.trust_class).ok_or_else(|| {
        anyhow::anyhow!(
            "session {session_id}'s connector record names an unknown trust class '{}'",
            row.trust_class
        )
    })?;
    let frozen_bindings = serde_json::from_str(&row.bindings).map_err(|err| {
        anyhow::anyhow!("session {session_id}'s frozen binding list does not read back: {err}")
    })?;
    Ok(Some(SessionConnectorRecord {
        trust_class,
        third_party_grant: row.third_party_grant,
        frozen_bindings,
    }))
}

/// Whether this REST server's own process carries the third-party grant
/// marker (`AH_THIRD_PARTY_GRANT`), the input of decision 22 and of the
/// server's other launch-time refusals of a third-party session
/// (`executor.rs`, `extensions_consume.rs`). Read on each call, like those.
pub fn server_under_third_party_grant() -> bool {
    matches!(
        ah_config_types::session_trust::third_party_grant_presence_from_env(),
        ah_config_types::session_trust::ThirdPartyGrantPresence::Present
    )
}

/// What an approved call's plan says of its requesting session
/// (`session_id`, `None` when the proposal names none): the session's
/// registered record, or that it has none on a server whose grant marker is
/// `server_under_third_party_grant`.
///
/// # Errors
///
/// The record cannot be read ([`session_connector_record`]).
pub async fn approved_call_session(
    db: &Database,
    tenant: &TenantContext,
    session_id: Option<&str>,
    server_under_third_party_grant: bool,
) -> anyhow::Result<ApprovedCallSession> {
    let record = match session_id {
        Some(session_id) => session_connector_record(db, tenant, session_id).await?,
        None => None,
    };
    Ok(match record {
        Some(record) => ApprovedCallSession::Registered { record },
        None => ApprovedCallSession::Unregistered {
            server_under_third_party_grant,
        },
    })
}
