// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for dynamic operations on authenticated endpoints
//! (Sensitive Data Sources SDS10; `specs/Sensitive-Data-Sources.md`
//! § "Authenticated endpoints as implemented (SDS10)").
//!
//! An endpoint with `allow-dynamic = true` lets an agent request an
//! operation outside its `allowed-operations`. The broker parks the request
//! on the session's Approval Bus registry; a human UI lists and answers it:
//!
//! - `GET  /api/v1/sessions/{id}/endpoint-approvals` →
//!   [`EndpointApprovalListResponse`]
//! - `POST /api/v1/sessions/{id}/endpoint-approvals/{rid}/decision`
//!   ← [`ResolveEndpointApprovalRequest`] → [`ResolveEndpointApprovalResponse`]
//!
//! Both are human-UI-only routes: only a GUI token or a signed-in WebUI
//! session reaches them, never an agent's session token, so an agent cannot
//! approve its own request. An unanswered request is refused when the
//! broker's timeout expires.

use serde::{Deserialize, Serialize};

/// A human's answer to a pending endpoint operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum EndpointDecision {
    /// Run this operation once.
    Allow,
    /// Run it, and admit the same operation for the rest of the session.
    AllowForSession,
    /// Refuse it.
    Deny,
}

/// A pending operation on an authenticated endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EndpointApproval {
    /// Request id, unique within the session.
    pub id: u64,
    /// The session asking.
    pub session_id: String,
    /// The endpoint source (`endpoint:<name>`).
    pub source: String,
    /// `postgres`, `http` or `grpc`.
    pub protocol: String,
    /// The operation's canonical text: a SQL statement without comments, an
    /// HTTP request's `METHOD /path`, or a gRPC method path.
    pub operation: String,
    /// Whether the broker classified the operation as read-only (a gRPC call
    /// never is: the protocol does not say).
    pub read_only: bool,
}

/// Response body for `GET /api/v1/sessions/{id}/endpoint-approvals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct EndpointApprovalListResponse {
    /// Pending requests, ordered by id.
    pub items: Vec<EndpointApproval>,
}

/// Request body for
/// `POST /api/v1/sessions/{id}/endpoint-approvals/{rid}/decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolveEndpointApprovalRequest {
    /// The decision.
    pub decision: EndpointDecision,
}

/// Response body for the endpoint-approval decision route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolveEndpointApprovalResponse {
    /// The request id.
    pub id: u64,
    /// Whether a pending request with this id was resolved.
    pub resolved: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_serialize_with_an_action_tag() {
        assert_eq!(
            serde_json::to_string(&EndpointDecision::AllowForSession).unwrap(),
            r#"{"action":"allow-for-session"}"#
        );
        let parsed: ResolveEndpointApprovalRequest =
            serde_json::from_str(r#"{"decision":{"action":"deny"}}"#).unwrap();
        assert_eq!(parsed.decision, EndpointDecision::Deny);
        assert!(
            serde_json::from_str::<ResolveEndpointApprovalRequest>(
                r#"{"decision":{"action":"maybe"}}"#
            )
            .is_err()
        );
    }
}
