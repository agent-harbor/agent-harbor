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
//! (`ah_local_db::SessionConnectorRecordStore`, migrations
//! `20261205001000_session_connector_records` and
//! `20261206000100_session_registration_tokens`) rather than in the session's
//! runtime document: every read-modify-write of a session
//! (`SessionStore::update_session`) rewrites that document from the copy it
//! read, so a record registered between the read and the write would be lost.
//! The table's primary key, the organization and the session, makes the record
//! immutable: a second registration is refused and nothing updates or deletes
//! it.
//!
//! **The registration** (decision 21). The server that places a session
//! mints its registration token ([`mint_registration_token`]) and hands it to
//! the session's launcher over the launch secrets
//! (`ah_proc_contain::launch_secrets::SessionRegistration`); the launcher
//! presents it on `POST /api/v1/sessions/{id}/connector-record`
//! (`handlers::session_connector_records`), which [`register_with_token`]
//! serves. The token is 256 random bits; the server keeps only its SHA-256,
//! with the session and the organization it was minted for, and the
//! registration that presents it erases it in the transaction that writes the
//! record. The record is written in the token's organization, for the token's
//! session only, so neither the request nor another organization chooses where
//! it lands. Nothing else writes a record: the session's own requests, the
//! connector tool gateway and proposals have no route to it.

use ah_extensions::approved_call::{
    ApprovedCallSession, SessionConnectorRecord, SessionTrustClassId,
};
use ah_local_db::{
    Database, SessionConnectorRecordContent, SessionConnectorRecordStore,
    SessionRegistrationTokenStore, TenantContext, TokenRegistration,
};

/// The prefix of every registration token, so a leak scan can recognise one.
const REGISTRATION_TOKEN_PREFIX: &str = "ahsrt_";

/// What [`register_with_token`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// The token was spent and the record stored.
    Registered,
    /// The token was spent; the session already has a record, which is
    /// unchanged: the second registration is refused (rule 5).
    AlreadyRegistered,
    /// The token is unknown, spent, or was minted for another session:
    /// nothing is written.
    InvalidToken,
}

/// The SHA-256 of `token`, hex-encoded: the only form of a registration token
/// the server keeps.
fn registration_token_hash(token: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(token.as_bytes()))
}

/// Mint `session_id`'s registration token in `org_id`, the organization the
/// session runs in: 256 random bits, of which only the hash is stored. A
/// token minted earlier for the session and not yet spent is replaced. The
/// caller hands the returned token to the session's launcher over the launch
/// secrets and keeps no copy.
///
/// # Errors
///
/// The operating system's random source or the database fails.
pub async fn mint_registration_token(
    db: &Database,
    org_id: &str,
    session_id: &str,
) -> anyhow::Result<String> {
    use rand::RngCore as _;
    let mut secret = [0u8; 32];
    rand::rngs::OsRng.try_fill_bytes(&mut secret)?;
    let token = format!("{REGISTRATION_TOKEN_PREFIX}{}", hex::encode(secret));
    SessionRegistrationTokenStore::for_database(db)
        .issue(org_id, session_id, &registration_token_hash(&token))
        .await?;
    Ok(token)
}

/// Spend `token` on a registration of `session_id` with `record`.
///
/// # Errors
///
/// The record cannot be encoded or the database fails.
pub async fn register_with_token(
    db: &Database,
    session_id: &str,
    token: &str,
    record: &SessionConnectorRecord,
) -> anyhow::Result<Registration> {
    let content = SessionConnectorRecordContent {
        trust_class: record.trust_class.id().to_string(),
        third_party_grant: record.third_party_grant,
        bindings: serde_json::to_string(&record.frozen_bindings)?,
    };
    Ok(
        match SessionRegistrationTokenStore::for_database(db)
            .register(&registration_token_hash(token), session_id, &content)
            .await?
        {
            TokenRegistration::Registered { .. } => Registration::Registered,
            TokenRegistration::AlreadyRegistered { .. } => Registration::AlreadyRegistered,
            TokenRegistration::NotThisSession | TokenRegistration::UnknownToken => {
                Registration::InvalidToken
            }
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
