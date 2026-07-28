// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request and response models for the tenant Portal API.
//!
//! # Why these are not the admin models
//!
//! The portal is single-tenant by construction: every response describes the
//! *caller's own* org, so an `org_id` field would be pure redundancy at best
//! and a leak vector at worst. The admin models ([`crate::models`]) carry
//! `org_id` because an operator's dashboard genuinely browses across orgs.
//!
//! Dropping `org_id` here is deliberate and is what the frontend contract
//! (`webui/app/src/services/portal/types.ts`) specifies: `PortalApiKey`,
//! `PortalUsageStats`, and `PortalQuotas` all omit it, while their admin
//! counterparts include it. `webui/e2e-tests/tests/portal/
//! e2e_tenant_cannot_access_other_tenants.spec.ts` asserts on that property
//! directly by scanning `/portal/*` response bodies for tenant identifiers.
//!
//! Request bodies that *are* identical to the admin ones
//! ([`crate::models::CreateApiKeyRequest`], [`crate::models::CreateApiKeyResponse`])
//! are reused as-is rather than cloned.

use crate::models::{ApiKeyResponse, QuotasResponse, UsageStatsResponse};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

// =============================================================================
// Tenant Information (Read-Only)
// =============================================================================

/// The caller's own org, as shown in the portal header and dashboard.
///
/// Read-only: portal users cannot rename or reconfigure their org, so this is
/// deliberately a strict subset of [`crate::models::TenantResponse`] with no
/// `status` and no `settings` (settings hold operator-set quotas, which are
/// surfaced through `GET /portal/quotas` instead).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PortalTenantInfo {
    /// Tenant UUID
    pub id: String,
    /// Display name
    pub name: String,
    /// URL-safe slug
    pub slug: String,
    /// Creation timestamp (ISO 8601)
    pub created_at: String,
}

// =============================================================================
// API Keys
// =============================================================================

/// API key metadata for the portal (no plaintext key, no owning-org id).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PortalApiKey {
    /// API key ID
    pub id: String,
    /// Optional description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Key prefix (first 8 chars) for identification
    pub key_prefix: String,
    /// Whether the key is currently active
    pub is_active: bool,
    /// Expiration timestamp (ISO 8601), if set
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Last used timestamp (ISO 8601), if ever used
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    /// Creation timestamp (ISO 8601)
    pub created_at: String,
}

impl From<ApiKeyResponse> for PortalApiKey {
    /// Narrow an admin key row onto the portal shape by dropping `org_id`.
    ///
    /// Going through the admin type keeps a single row-mapping implementation
    /// ([`crate::api_keys::api_key_response_from_row`]) and makes the field
    /// that must not be exposed disappear in exactly one place.
    fn from(key: ApiKeyResponse) -> Self {
        let ApiKeyResponse {
            id,
            org_id: _,
            description,
            key_prefix,
            is_active,
            expires_at,
            last_used_at,
            created_at,
        } = key;

        Self {
            id,
            description,
            key_prefix,
            is_active,
            expires_at,
            last_used_at,
            created_at,
        }
    }
}

/// List of the caller's API keys.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PortalApiKeyListResponse {
    /// List of API keys
    pub keys: Vec<PortalApiKey>,
    /// Total number of keys
    pub total: u64,
}

// =============================================================================
// Usage and Quotas
// =============================================================================

/// Usage statistics for the caller's own org.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PortalUsageStats {
    /// Number of API requests in the current day
    pub requests_today: u64,
    /// Total storage used in bytes
    pub storage_bytes_used: u64,
    /// Number of currently active sessions
    pub active_sessions: u32,
    /// Total number of executors
    pub executor_count: u32,
    /// Timestamp when statistics were computed (ISO 8601)
    pub computed_at: String,
}

impl From<UsageStatsResponse> for PortalUsageStats {
    fn from(stats: UsageStatsResponse) -> Self {
        let UsageStatsResponse {
            org_id: _,
            requests_today,
            storage_bytes_used,
            active_sessions,
            executor_count,
            computed_at,
        } = stats;

        Self {
            requests_today,
            storage_bytes_used,
            active_sessions,
            executor_count,
            computed_at,
        }
    }
}

/// Quota limits for the caller's own org (read-only in the portal).
///
/// An absent field means "no limit configured". Only an operator can change
/// these; the portal has no quota-write endpoint by design.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PortalQuotas {
    /// Maximum requests per day
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_requests_per_day: Option<u64>,
    /// Maximum storage in bytes
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_storage_bytes: Option<u64>,
    /// Maximum concurrent sessions
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_sessions: Option<u32>,
    /// Maximum number of executors
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_executors: Option<u32>,
}

impl From<QuotasResponse> for PortalQuotas {
    fn from(quotas: QuotasResponse) -> Self {
        let QuotasResponse {
            org_id: _,
            max_requests_per_day,
            max_storage_bytes,
            max_concurrent_sessions,
            max_executors,
        } = quotas;

        Self {
            max_requests_per_day,
            max_storage_bytes,
            max_concurrent_sessions,
            max_executors,
        }
    }
}

// =============================================================================
// Support Tickets
// =============================================================================

/// Priority level for support tickets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SupportTicketPriority {
    /// General questions, minor issues
    Low,
    /// Issues affecting functionality
    Medium,
    /// Critical issues affecting work
    High,
    /// Service outage or security issue
    Urgent,
}

impl SupportTicketPriority {
    /// Stored/serialised form.
    pub fn as_str(self) -> &'static str {
        match self {
            SupportTicketPriority::Low => "low",
            SupportTicketPriority::Medium => "medium",
            SupportTicketPriority::High => "high",
            SupportTicketPriority::Urgent => "urgent",
        }
    }

    /// Advertised first-response target for this priority.
    ///
    /// The wording matches the "Need Immediate Help?" panel the portal renders
    /// next to the form (`webui/app/src/components/portal/SupportTicketForm.tsx`),
    /// so the acknowledgement cannot contradict the page it appears on.
    pub fn estimated_response_time(self) -> &'static str {
        match self {
            SupportTicketPriority::Urgent => "4 hours",
            SupportTicketPriority::High => "8 hours",
            SupportTicketPriority::Medium => "24 hours",
            SupportTicketPriority::Low => "48 hours",
        }
    }
}

/// Category of support ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SupportTicketCategory {
    /// General inquiry
    General,
    /// Billing question
    Billing,
    /// Technical support
    Technical,
    /// Security concern
    Security,
    /// Feature request
    FeatureRequest,
    /// Anything else
    Other,
}

impl SupportTicketCategory {
    /// Stored/serialised form.
    pub fn as_str(self) -> &'static str {
        match self {
            SupportTicketCategory::General => "general",
            SupportTicketCategory::Billing => "billing",
            SupportTicketCategory::Technical => "technical",
            SupportTicketCategory::Security => "security",
            SupportTicketCategory::FeatureRequest => "feature_request",
            SupportTicketCategory::Other => "other",
        }
    }
}

/// Request to open a support ticket.
///
/// The org is *not* part of this body: it comes from the authenticated portal
/// identity. Field limits mirror the portal form's `maxLength` attributes so a
/// value the UI accepts is never rejected by the server and vice versa.
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateSupportTicketRequest {
    /// Brief summary of the issue
    #[validate(length(min = 1, max = 200))]
    pub subject: String,

    /// Detailed description of the issue
    #[validate(length(min = 1, max = 10000))]
    pub description: String,

    /// Priority level
    pub priority: SupportTicketPriority,

    /// Category of the ticket
    pub category: SupportTicketCategory,

    /// Optional contact email (defaults to the account's own address)
    #[validate(length(max = 254), regex(path = "*EMAIL_REGEX"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
}

/// Acknowledgement returned after a ticket is stored.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateSupportTicketResponse {
    /// Ticket ID
    pub id: String,
    /// Human-readable ticket number
    pub ticket_number: String,
    /// Confirmation message
    pub message: String,
    /// Estimated response time
    pub estimated_response_time: String,
}

// =============================================================================
// Validation Helpers
// =============================================================================

lazy_static::lazy_static! {
    /// Pragmatic email shape check for the optional support contact address.
    ///
    /// This deliberately does not attempt RFC 5322: the address is only used to
    /// reply to the ticket, so the goal is to reject obvious typos and anything
    /// containing whitespace or control characters, not to be exhaustive.
    static ref EMAIL_REGEX: regex::Regex =
        regex::Regex::new(r"^[^@\s]+@[^@\s.]+(\.[^@\s.]+)+$").unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_api_key_drops_the_owning_org_id() {
        let admin = ApiKeyResponse {
            id: "key-1".to_string(),
            org_id: "org-that-must-not-be-serialised".to_string(),
            description: Some("CI runner".to_string()),
            key_prefix: "ah_a1b2c3d4...".to_string(),
            is_active: true,
            expires_at: None,
            last_used_at: None,
            created_at: "2026-07-28T00:00:00.000Z".to_string(),
        };

        let portal: PortalApiKey = admin.into();
        let json = serde_json::to_string(&portal).unwrap();

        assert!(!json.contains("org_id"));
        assert!(!json.contains("org-that-must-not-be-serialised"));
        // Optional fields that are unset are omitted entirely, matching the
        // frontend's `expires_at?` / `last_used_at?` optional properties.
        assert!(!json.contains("expires_at"));
        assert!(!json.contains("last_used_at"));
        assert!(json.contains("\"key_prefix\":\"ah_a1b2c3d4...\""));
        assert!(json.contains("\"is_active\":true"));
    }

    #[test]
    fn portal_usage_and_quotas_drop_the_owning_org_id() {
        let usage: PortalUsageStats = UsageStatsResponse {
            org_id: "org-secret".to_string(),
            requests_today: 7,
            storage_bytes_used: 1024,
            active_sessions: 1,
            executor_count: 2,
            computed_at: "2026-07-28T00:00:00.000Z".to_string(),
        }
        .into();
        let usage_json = serde_json::to_string(&usage).unwrap();
        assert!(!usage_json.contains("org_id"));
        assert!(!usage_json.contains("org-secret"));
        assert!(usage_json.contains("\"requests_today\":7"));

        let quotas: PortalQuotas = QuotasResponse {
            org_id: "org-secret".to_string(),
            max_requests_per_day: Some(10),
            max_storage_bytes: None,
            max_concurrent_sessions: None,
            max_executors: None,
        }
        .into();
        let quotas_json = serde_json::to_string(&quotas).unwrap();
        assert!(!quotas_json.contains("org_id"));
        assert!(!quotas_json.contains("org-secret"));
        assert_eq!(quotas_json, "{\"max_requests_per_day\":10}");
    }

    #[test]
    fn support_ticket_enums_match_the_frontend_string_unions() {
        for (priority, expected) in [
            (SupportTicketPriority::Low, "low"),
            (SupportTicketPriority::Medium, "medium"),
            (SupportTicketPriority::High, "high"),
            (SupportTicketPriority::Urgent, "urgent"),
        ] {
            assert_eq!(
                serde_json::to_string(&priority).unwrap(),
                format!("\"{expected}\"")
            );
            assert_eq!(priority.as_str(), expected);
        }

        for (category, expected) in [
            (SupportTicketCategory::General, "general"),
            (SupportTicketCategory::Billing, "billing"),
            (SupportTicketCategory::Technical, "technical"),
            (SupportTicketCategory::Security, "security"),
            (SupportTicketCategory::FeatureRequest, "feature_request"),
            (SupportTicketCategory::Other, "other"),
        ] {
            assert_eq!(
                serde_json::to_string(&category).unwrap(),
                format!("\"{expected}\"")
            );
            assert_eq!(category.as_str(), expected);
        }
    }

    #[test]
    fn support_ticket_validation_rejects_empty_and_oversized_fields() {
        let valid = CreateSupportTicketRequest {
            subject: "Cannot start a session".to_string(),
            description: "Steps to reproduce...".to_string(),
            priority: SupportTicketPriority::High,
            category: SupportTicketCategory::Technical,
            contact_email: Some("dev@example.com".to_string()),
        };
        assert!(valid.validate().is_ok());

        let empty_subject = CreateSupportTicketRequest {
            subject: String::new(),
            ..valid.clone()
        };
        assert!(empty_subject.validate().is_err());

        let long_subject = CreateSupportTicketRequest {
            subject: "x".repeat(201),
            ..valid.clone()
        };
        assert!(long_subject.validate().is_err());

        let long_description = CreateSupportTicketRequest {
            description: "x".repeat(10_001),
            ..valid.clone()
        };
        assert!(long_description.validate().is_err());

        for bad_email in ["not-an-email", "a@b", "two@@example.com", "a b@example.com"] {
            let request = CreateSupportTicketRequest {
                contact_email: Some(bad_email.to_string()),
                ..valid.clone()
            };
            assert!(
                request.validate().is_err(),
                "expected {bad_email} to be rejected"
            );
        }
    }

    #[test]
    fn estimated_response_time_is_shorter_for_higher_priority() {
        assert_eq!(
            SupportTicketPriority::Urgent.estimated_response_time(),
            "4 hours"
        );
        assert_eq!(
            SupportTicketPriority::High.estimated_response_time(),
            "8 hours"
        );
        assert_eq!(
            SupportTicketPriority::Medium.estimated_response_time(),
            "24 hours"
        );
        assert_eq!(
            SupportTicketPriority::Low.estimated_response_time(),
            "48 hours"
        );
    }
}
