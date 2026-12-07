// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/connector-record`: a session's launcher
//! registers the session's connector record, before the agent starts (platform
//! `specs/Third-Party-Web-Integration.md` § "Department SaaS connector hosts
//! through the out-of-uid broker", rule 5 first bullet, decision 21;
//! `specs/REST-Service/API.md` § "Register a session's connector record").
//!
//! The request authenticates itself by the session's single-use registration
//! token in its body ([`SessionConnectorRecordRegistration`]), which this
//! server minted when it placed the session and handed to the launcher over
//! the launch secrets. Nothing else authenticates a registration: the route is
//! tenant-exempt (`middleware::tenant::is_tenant_exempt_path`) and reads no
//! principal, so a REST credential, a UI credential or no credential at all is
//! worth nothing here, and a session capability token (`AhSessionToken`) is
//! refused before this handler by the data-endpoint layer, as on every route
//! that is not a session route. The record is written in the organization the
//! token was minted for, for the token's session only
//! ([`crate::session_connector_record::register_with_token`]).
//!
//! Status codes: `201` registered; `401` (`invalid_registration_token`) the
//! token is unknown, already spent, or was minted for another session; `409`
//! (`session_already_registered`) the session already has a record, which is
//! unchanged (the token is spent all the same); `400`
//! (`invalid_registration`) a body that does not parse, with nothing spent;
//! `404` on a multi-tenant server, which runs no approved calls; `500` the
//! database failed.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use ah_extensions::approved_call::SessionConnectorRecordRegistration;

use crate::config::DeploymentMode;
use crate::handlers::api_key_session::error;
use crate::session_connector_record::{Registration, register_with_token};
use crate::state::AppState;

/// The route, under `/api/v1`.
pub const ROUTE: &str = "/sessions/:id/connector-record";

/// Whether `path` is the registration route
/// (`/api/v1/sessions/{id}/connector-record`), which authenticates its own
/// caller by the registration token and is therefore tenant-exempt.
pub fn is_registration_path(path: &str) -> bool {
    path.strip_prefix("/api/v1/sessions/")
        .and_then(|rest| rest.strip_suffix("/connector-record"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

/// `POST /api/v1/sessions/{id}/connector-record`.
pub async fn register_session_connector_record(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    if state.config.deployment_mode == DeploymentMode::MultiTenant {
        return error(
            StatusCode::NOT_FOUND,
            "not_found",
            "session connector records are not kept on a multi-tenant server: it runs no \
             approved connector calls",
        );
    }
    // Parsed here rather than by the `Json` extractor, so a malformed body is
    // answered with this route's error shape and spends nothing.
    let registration: SessionConnectorRecordRegistration = match serde_json::from_slice(&body) {
        Ok(registration) => registration,
        Err(parse) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_registration",
                &format!("the registration does not parse: {parse}"),
            );
        }
    };
    let outcome = register_with_token(
        &state.db,
        &session_id,
        &registration.registration_token,
        &registration.record,
    )
    .await;
    match outcome {
        Ok(Registration::Registered) => {
            tracing::info!(
                target: "ah_audit",
                event = "session_connector_record_registered",
                session_id = %session_id,
                trust_class = registration.record.trust_class.id(),
                third_party_grant = registration.record.third_party_grant,
                bindings = registration.record.frozen_bindings.len(),
                "registered a session's connector record"
            );
            StatusCode::CREATED.into_response()
        }
        Ok(Registration::AlreadyRegistered) => {
            tracing::warn!(
                target: "ah_audit",
                event = "session_connector_record_refused",
                session_id = %session_id,
                reason = "already_registered",
                "refused a second registration of a session's connector record"
            );
            error(
                StatusCode::CONFLICT,
                "session_already_registered",
                "the session already has a connector record, which is never changed",
            )
        }
        Ok(Registration::InvalidToken) => {
            tracing::warn!(
                target: "ah_audit",
                event = "session_connector_record_refused",
                session_id = %session_id,
                reason = "invalid_registration_token",
                "refused a registration of a session's connector record"
            );
            error(
                StatusCode::UNAUTHORIZED,
                "invalid_registration_token",
                "the registration token is not one this server holds for this session",
            )
        }
        Err(failure) => {
            tracing::error!(
                session_id = %session_id,
                "registering a session's connector record failed: {failure:#}"
            );
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "registration_failed",
                "the server could not record the registration",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_registration_path;

    #[test]
    fn only_the_registration_route_is_matched() {
        assert!(is_registration_path(
            "/api/v1/sessions/s-1/connector-record"
        ));
        for other in [
            "/api/v1/sessions//connector-record",
            "/api/v1/sessions/a/b/connector-record",
            "/api/v1/sessions/s-1/connector-record/x",
            "/api/v1/sessions/s-1",
            "/sessions/s-1/connector-record",
            "/api/v1/proposals",
        ] {
            assert!(!is_registration_path(other), "{other}");
        }
    }
}
