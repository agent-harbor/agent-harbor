// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Support ticket submission for tenants.
//!
//! Tickets are persisted in `support_tickets` (migration
//! `20260728000002_add_support_tickets`). The endpoint deliberately does not
//! fabricate an acknowledgement for a ticket it never stored: if the insert
//! fails the caller gets an error, not a ticket number for a ticket nobody has.

use crate::portal::audit::record_portal_audit_event_on;
use crate::portal::auth::PortalActor;
use crate::portal::models::{CreateSupportTicketRequest, CreateSupportTicketResponse};
use crate::tenants::{AdminApiError, AdminApiState};
use axum::{Extension, Json, extract::State, http::StatusCode, response::IntoResponse};
use rand::RngCore;
use rand::rngs::OsRng;
use std::sync::Arc;
use tracing::info;
use validator::Validate;

/// How many times to retry if a generated ticket number is already taken.
const TICKET_NUMBER_ATTEMPTS: usize = 5;

/// Generate a human-readable ticket handle, e.g. `AH-20260728-3F9A2C71`.
///
/// The random component is drawn from `OsRng` rather than a per-org counter or
/// a global sequence. A sequential number would leak the deployment's total
/// ticket volume to every tenant that opens one, and an org-derived number
/// would leak the org itself; neither is acceptable for a value that is printed
/// in the UI and quoted in emails.
fn generate_ticket_number() -> String {
    let mut bytes = [0u8; 4];
    OsRng.fill_bytes(&mut bytes);
    format!(
        "AH-{}-{}",
        chrono::Utc::now().format("%Y%m%d"),
        hex::encode_upper(bytes)
    )
}

/// Submit a support ticket on behalf of the caller's own org.
///
/// # Security
/// Requires portal authentication. The owning org is taken from the
/// authenticated identity: the request body carries no org field, so a caller
/// cannot file a ticket against another tenant (which would both pollute that
/// tenant's history and confirm its existence).
///
/// # Response
/// A ticket number and an expected first-response window derived from the
/// selected priority.
#[utoipa::path(
    post,
    path = "/portal/support/tickets",
    request_body = CreateSupportTicketRequest,
    responses(
        (status = 201, description = "Ticket submitted", body = CreateSupportTicketResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn create_support_ticket(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
    Json(request): Json<CreateSupportTicketRequest>,
) -> Result<impl IntoResponse, AdminApiError> {
    request.validate()?;

    let mut tx = state.begin_tenant_operation(actor.org_id()).await?;
    let response = persist_support_ticket_on(&state, tx.as_mut(), actor.org_id(), &request).await?;
    let ticket_id = response.id.clone();
    let ticket_number = response.ticket_number.clone();

    info!("Portal: opened support ticket {}", ticket_number);

    // The subject and description stay out of the audit log: they are
    // customer free-form text and may contain exactly the sensitive detail a
    // "security concern" ticket is about. The ticket row is the record.
    record_portal_audit_event_on(
        &state,
        tx.as_mut(),
        &actor,
        "create_support_ticket",
        format!("portal:support_ticket:{}", ticket_id),
        serde_json::json!({
            "support_ticket_id": ticket_id,
            "priority": request.priority.as_str(),
            "category": request.category.as_str(),
        }),
    )
    .await?;
    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(response)))
}

/// Persist one support ticket on the caller-owned signed organization
/// transaction. The HTTP handler writes the corresponding audit event on the
/// same transaction before committing either row.
pub(crate) async fn persist_support_ticket_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    request: &CreateSupportTicketRequest,
) -> Result<CreateSupportTicketResponse, AdminApiError> {
    persist_support_ticket_on_with_generator(state, conn, org_id, request, || {
        Some(generate_ticket_number())
    })
    .await
}

#[cfg(test)]
pub(crate) async fn persist_support_ticket_on_with_candidates<I>(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    request: &CreateSupportTicketRequest,
    candidates: I,
) -> Result<CreateSupportTicketResponse, AdminApiError>
where
    I: IntoIterator<Item = String>,
{
    let mut candidates = candidates.into_iter();
    persist_support_ticket_on_with_generator(state, conn, org_id, request, || candidates.next())
        .await
}

async fn persist_support_ticket_on_with_generator<F>(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    request: &CreateSupportTicketRequest,
    mut next_ticket_number: F,
) -> Result<CreateSupportTicketResponse, AdminApiError>
where
    F: FnMut() -> Option<String>,
{
    let ticket_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    // Allocation and insertion are one statement. A preceding SELECT would be
    // both racy and incomplete under organization RLS (another org's globally
    // unique handle is intentionally invisible to this request). PostgreSQL
    // and SQLite both support this conflict form; a collision simply draws a
    // fresh handle while the caller-owned transaction remains usable.
    for _ in 0..TICKET_NUMBER_ATTEMPTS {
        let Some(ticket_number) = next_ticket_number() else {
            break;
        };
        let sql = state.portable_sql_conn(
            conn,
            "INSERT INTO support_tickets
                 (id, org_id, ticket_number, subject, description, priority, category,
                  contact_email, status, created_at, updated_at)
             VALUES (?, @UUID@, ?, ?, ?, ?, ?, ?, 'open', ?, ?)
             ON CONFLICT(ticket_number) DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(&ticket_id)
            .bind(org_id)
            .bind(&ticket_number)
            .bind(&request.subject)
            .bind(&request.description)
            .bind(request.priority.as_str())
            .bind(request.category.as_str())
            .bind(&request.contact_email)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        if inserted.rows_affected() == 1 {
            return Ok(CreateSupportTicketResponse {
                id: ticket_id,
                ticket_number,
                message: "Your support ticket has been received. Our team will follow up by email."
                    .to_string(),
                estimated_response_time: request.priority.estimated_response_time().to_string(),
            });
        }
    }

    Err(AdminApiError::Conflict(
        "Could not allocate a ticket number, please retry".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_numbers_are_dated_and_random() {
        let today = chrono::Utc::now().format("%Y%m%d").to_string();
        let mut seen = std::collections::HashSet::new();

        for _ in 0..64 {
            let number = generate_ticket_number();
            assert!(number.starts_with(&format!("AH-{today}-")), "{number}");

            let random_part = number.rsplit('-').next().unwrap();
            assert_eq!(random_part.len(), 8, "{number}");
            assert!(
                random_part.chars().all(|c| c.is_ascii_hexdigit() && !c.is_lowercase()),
                "{number}"
            );

            seen.insert(number);
        }

        // 32 bits of entropy per number: 64 draws colliding would be a broken
        // generator, not bad luck.
        assert_eq!(seen.len(), 64);
    }
}
