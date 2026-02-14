// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request and response models for the Admin API.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

// =============================================================================
// Tenant Models
// =============================================================================

/// Request to create a new tenant.
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateTenantRequest {
    /// Display name for the tenant (e.g., "Acme Corporation")
    #[validate(length(min = 1, max = 255))]
    pub name: String,

    /// URL-safe identifier/slug (e.g., "acme-corp")
    /// Must be unique across all tenants
    #[validate(length(min = 1, max = 64), regex(path = "*SLUG_REGEX"))]
    pub slug: String,

    /// Optional tenant-specific settings (JSON object)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
}

/// Request to update an existing tenant.
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
pub struct UpdateTenantRequest {
    /// Updated display name
    #[validate(length(min = 1, max = 255))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Updated tenant status
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<TenantStatus>,

    /// Updated tenant-specific settings
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
}

/// Tenant status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum TenantStatus {
    /// Tenant is active and can access the system
    Active,
    /// Tenant is suspended (cannot access system)
    Suspended,
    /// Tenant is soft-deleted (hidden but data preserved)
    Deleted,
}

impl std::fmt::Display for TenantStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TenantStatus::Active => write!(f, "active"),
            TenantStatus::Suspended => write!(f, "suspended"),
            TenantStatus::Deleted => write!(f, "deleted"),
        }
    }
}

impl std::str::FromStr for TenantStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "active" => Ok(TenantStatus::Active),
            "suspended" => Ok(TenantStatus::Suspended),
            "deleted" => Ok(TenantStatus::Deleted),
            _ => Err(format!("Invalid tenant status: {}", s)),
        }
    }
}

/// Response containing tenant details.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantResponse {
    /// Tenant UUID
    pub id: String,
    /// Display name
    pub name: String,
    /// URL-safe slug
    pub slug: String,
    /// Tenant status
    pub status: TenantStatus,
    /// Tenant-specific settings (JSON object)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
    /// Creation timestamp (ISO 8601)
    pub created_at: String,
    /// Last update timestamp (ISO 8601)
    pub updated_at: String,
}

/// Paginated list of tenants.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantListResponse {
    /// List of tenants
    pub tenants: Vec<TenantResponse>,
    /// Total number of tenants (before pagination)
    pub total: u64,
    /// Pagination cursor for next page (if available)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// =============================================================================
// Quota Models
// =============================================================================

/// Tenant quotas (resource limits).
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
pub struct QuotasRequest {
    /// Maximum requests per day (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_requests_per_day: Option<u64>,

    /// Maximum storage in bytes (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_storage_bytes: Option<u64>,

    /// Maximum concurrent sessions (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_sessions: Option<u32>,

    /// Maximum number of executors (None = unlimited)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_executors: Option<u32>,
}

/// Response containing tenant quotas.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct QuotasResponse {
    /// Tenant ID
    pub tenant_id: String,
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

// =============================================================================
// API Key Models
// =============================================================================

/// Request to create a new API key.
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema)]
pub struct CreateApiKeyRequest {
    /// Optional description/name for the API key
    #[validate(length(max = 255))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Optional expiration time (ISO 8601 timestamp)
    /// If not provided, the key never expires
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// Response after creating an API key.
///
/// IMPORTANT: The plaintext key is only returned once during creation.
/// It cannot be retrieved later.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CreateApiKeyResponse {
    /// API key ID
    pub id: String,
    /// The plaintext API key (only shown once!)
    pub key: String,
    /// Optional description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Expiration timestamp (ISO 8601), if set
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// Creation timestamp (ISO 8601)
    pub created_at: String,
}

/// Response containing API key metadata (without plaintext key).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKeyResponse {
    /// API key ID
    pub id: String,
    /// Tenant ID this key belongs to
    pub tenant_id: String,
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

/// List of API keys.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiKeyListResponse {
    /// List of API keys
    pub keys: Vec<ApiKeyResponse>,
    /// Total number of keys
    pub total: u64,
}

// =============================================================================
// Usage Statistics Models
// =============================================================================

/// Usage statistics for a tenant.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageStatsResponse {
    /// Tenant ID
    pub tenant_id: String,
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

// =============================================================================
// Audit Log Models
// =============================================================================

/// Query parameters for filtering audit logs.
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema, utoipa::IntoParams)]
pub struct AuditLogQuery {
    /// Filter by tenant ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,

    /// Filter by session ID
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,

    /// Filter by event type
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,

    /// Filter by path (contains match)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,

    /// Show only denied events
    #[serde(default)]
    pub denied_only: bool,

    /// Start timestamp (Unix seconds)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time: Option<i64>,

    /// End timestamp (Unix seconds)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<i64>,

    /// Maximum number of results
    #[validate(range(min = 1, max = 1000))]
    #[serde(default = "default_limit")]
    pub limit: usize,

    /// Number of results to skip (offset)
    #[serde(default)]
    pub offset: usize,
}

fn default_limit() -> usize {
    100
}

/// Single audit log entry.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuditLogEntry {
    /// Event ID
    pub id: u64,
    /// Tenant ID
    pub tenant_id: String,
    /// Session ID (if associated with a session)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Event timestamp (Unix seconds)
    pub timestamp: i64,
    /// Event type (e.g., "fs_access_decision", "api_call")
    pub event_type: String,
    /// File path or resource identifier
    pub path: String,
    /// Operation performed
    pub operation: String,
    /// Process ID
    pub pid: i32,
    /// Whether the operation was allowed
    pub allowed: bool,
    /// Reason for decision (especially important for denials)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Additional details (JSON object)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    /// Creation timestamp (ISO 8601)
    pub created_at: String,
}

/// Paginated audit log response.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuditLogResponse {
    /// List of audit log entries
    pub entries: Vec<AuditLogEntry>,
    /// Total number of matching entries (before pagination)
    pub total: u64,
}

// =============================================================================
// Pagination Models
// =============================================================================

/// Generic pagination query parameters.
#[derive(Debug, Clone, Serialize, Deserialize, Validate, ToSchema, utoipa::IntoParams)]
pub struct PaginationQuery {
    /// Cursor for pagination (opaque string from previous response)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,

    /// Maximum number of results per page
    #[validate(range(min = 1, max = 100))]
    #[serde(default = "default_page_limit")]
    pub limit: usize,
}

fn default_page_limit() -> usize {
    20
}

// =============================================================================
// Error Response
// =============================================================================

/// Standard error response.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorResponse {
    /// Error code/type
    pub error: String,
    /// Human-readable error message
    pub message: String,
    /// Optional additional details
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

// =============================================================================
// Validation Helpers
// =============================================================================

lazy_static::lazy_static! {
    /// Regex for validating tenant slugs.
    /// Allows lowercase letters, numbers, and hyphens.
    /// Must start with a letter and cannot end with a hyphen.
    /// Supports single-character slugs (just a letter) or multi-character slugs.
    static ref SLUG_REGEX: regex::Regex =
        regex::Regex::new(r"^[a-z]([a-z0-9-]*[a-z0-9])?$").unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slug_validation() {
        // Valid slugs
        assert!(SLUG_REGEX.is_match("acme-corp"));
        assert!(SLUG_REGEX.is_match("test123"));
        assert!(SLUG_REGEX.is_match("a"));
        assert!(SLUG_REGEX.is_match("my-company-2024"));

        // Invalid slugs
        assert!(!SLUG_REGEX.is_match("Acme-Corp")); // uppercase
        assert!(!SLUG_REGEX.is_match("acme_corp")); // underscore
        assert!(!SLUG_REGEX.is_match("-acme")); // starts with hyphen
        assert!(!SLUG_REGEX.is_match("acme-")); // ends with hyphen
        assert!(!SLUG_REGEX.is_match("123test")); // starts with number
        assert!(!SLUG_REGEX.is_match("")); // empty
    }

    #[test]
    fn test_tenant_status_parsing() {
        assert_eq!(
            "active".parse::<TenantStatus>().unwrap(),
            TenantStatus::Active
        );
        assert_eq!(
            "suspended".parse::<TenantStatus>().unwrap(),
            TenantStatus::Suspended
        );
        assert_eq!(
            "deleted".parse::<TenantStatus>().unwrap(),
            TenantStatus::Deleted
        );
        assert_eq!(
            "Active".parse::<TenantStatus>().unwrap(),
            TenantStatus::Active
        ); // case insensitive
        assert!("invalid".parse::<TenantStatus>().is_err());
    }

    #[test]
    fn test_tenant_status_display() {
        assert_eq!(TenantStatus::Active.to_string(), "active");
        assert_eq!(TenantStatus::Suspended.to_string(), "suspended");
        assert_eq!(TenantStatus::Deleted.to_string(), "deleted");
    }
}
