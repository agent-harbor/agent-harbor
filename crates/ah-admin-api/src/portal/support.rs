// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Support ticket submission for tenants.
//!
//! Tickets are persisted in `support_tickets` (migration
//! `20260728000002_add_support_tickets`). The endpoint deliberately does not
//! fabricate an acknowledgement for a ticket it never stored: if the insert
//! fails the caller gets an error, not a ticket number for a ticket nobody has.

use crate::portal::audit::record_portal_audit_event;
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

    let response = persist_support_ticket(&state, actor.org_id(), &request).await?;
    let ticket_id = response.id.clone();
    let ticket_number = response.ticket_number.clone();

    info!("Portal: opened support ticket {}", ticket_number);

    // The subject and description stay out of the audit log: they are
    // customer free-form text and may contain exactly the sensitive detail a
    // "security concern" ticket is about. The ticket row is the record.
    record_portal_audit_event(
        &state,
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

    Ok((StatusCode::CREATED, Json(response)))
}

/// Persist one support ticket inside the caller's signed organization
/// transaction. Auditing remains a separate required step in the HTTP handler:
/// the real-hosted request-role test exercises this registered relation without
/// granting or pretending support for the still-unported `audit_events` table.
pub(crate) async fn persist_support_ticket(
    state: &Arc<AdminApiState>,
    org_id: &str,
    request: &CreateSupportTicketRequest,
) -> Result<CreateSupportTicketResponse, AdminApiError> {
    let ticket_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let mut tx = state.begin_tenant_operation(org_id).await?;

    let mut ticket_number = None;
    for _ in 0..TICKET_NUMBER_ATTEMPTS {
        let candidate = generate_ticket_number();
        let sql = state.portable_sql_conn(
            tx.as_mut(),
            "SELECT COUNT(*) FROM support_tickets WHERE ticket_number = ?",
        );
        let taken: i64 = sqlx::query_scalar(&sql).bind(&candidate).fetch_one(tx.as_mut()).await?;
        if taken == 0 {
            ticket_number = Some(candidate);
            break;
        }
    }

    let ticket_number = ticket_number.ok_or_else(|| {
        AdminApiError::BadRequest("Could not allocate a ticket number, please retry".to_string())
    })?;

    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "INSERT INTO support_tickets
             (id, org_id, ticket_number, subject, description, priority, category,
              contact_email, status, created_at, updated_at)
         VALUES (?, @UUID@, ?, ?, ?, ?, ?, ?, 'open', ?, ?)",
    );
    sqlx::query(&sql)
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
        .execute(tx.as_mut())
        .await?;
    tx.commit().await?;

    Ok(CreateSupportTicketResponse {
        id: ticket_id,
        ticket_number,
        message: "Your support ticket has been received. Our team will follow up by email."
            .to_string(),
        estimated_response_time: request.priority.estimated_response_time().to_string(),
    })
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
