/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * TypeScript types for the Portal API.
 *
 * These types are scoped to the current tenant's data only.
 * Unlike admin types, portal types don't include cross-tenant operations.
 *
 * @see /platform/crates/ah-admin-api/src/models.rs for the canonical type definitions
 */

// =============================================================================
// Tenant Types (Read-Only for Portal)
// =============================================================================

/**
 * Current tenant's basic information (read-only for portal users).
 */
export interface PortalTenantInfo {
  /** Tenant UUID */
  id: string;
  /** Display name */
  name: string;
  /** URL-safe slug */
  slug: string;
  /** Creation timestamp (ISO 8601) */
  created_at: string;
}

// =============================================================================
// API Key Types
// =============================================================================

/**
 * Request to create a new API key.
 */
export interface PortalCreateApiKeyRequest {
  /** Optional description/name for the API key */
  description?: string;
  /** Optional expiration time (ISO 8601 timestamp) */
  expires_at?: string;
}

/**
 * Response after creating an API key.
 * IMPORTANT: The plaintext key is only returned once during creation.
 */
export interface PortalCreateApiKeyResponse {
  /** API key ID */
  id: string;
  /** The plaintext API key (only shown once!) */
  key: string;
  /** Optional description */
  description?: string;
  /** Expiration timestamp (ISO 8601), if set */
  expires_at?: string;
  /** Creation timestamp (ISO 8601) */
  created_at: string;
}

/**
 * API key metadata (without plaintext key).
 */
export interface PortalApiKey {
  /** API key ID */
  id: string;
  /** Optional description */
  description?: string;
  /** Key prefix (first 8 chars) for identification */
  key_prefix: string;
  /** Whether the key is currently active */
  is_active: boolean;
  /** Expiration timestamp (ISO 8601), if set */
  expires_at?: string;
  /** Last used timestamp (ISO 8601), if ever used */
  last_used_at?: string;
  /** Creation timestamp (ISO 8601) */
  created_at: string;
}

/**
 * List of API keys for the current tenant.
 */
export interface PortalApiKeyListResponse {
  /** List of API keys */
  keys: PortalApiKey[];
  /** Total number of keys */
  total: number;
}

// =============================================================================
// Usage Statistics Types
// =============================================================================

/**
 * Usage statistics for the current tenant.
 */
export interface PortalUsageStats {
  /** Number of API requests in the current day */
  requests_today: number;
  /** Total storage used in bytes */
  storage_bytes_used: number;
  /** Number of currently active sessions */
  active_sessions: number;
  /** Total number of executors */
  executor_count: number;
  /** Timestamp when statistics were computed (ISO 8601) */
  computed_at: string;
}

/**
 * Quota information for the current tenant (read-only).
 */
export interface PortalQuotas {
  /** Maximum requests per day */
  max_requests_per_day?: number;
  /** Maximum storage in bytes */
  max_storage_bytes?: number;
  /** Maximum concurrent sessions */
  max_concurrent_sessions?: number;
  /** Maximum number of executors */
  max_executors?: number;
}

// =============================================================================
// Support Ticket Types
// =============================================================================

/**
 * Priority level for support tickets.
 */
export type SupportTicketPriority = 'low' | 'medium' | 'high' | 'urgent';

/**
 * Category of support ticket.
 */
export type SupportTicketCategory =
  | 'general'
  | 'billing'
  | 'technical'
  | 'security'
  | 'feature_request'
  | 'other';

/**
 * Request to create a new support ticket.
 */
export interface CreateSupportTicketRequest {
  /** Brief summary of the issue */
  subject: string;
  /** Detailed description of the issue */
  description: string;
  /** Priority level */
  priority: SupportTicketPriority;
  /** Category of the ticket */
  category: SupportTicketCategory;
  /** Optional contact email (defaults to tenant email) */
  contact_email?: string;
}

/**
 * Response after creating a support ticket.
 */
export interface CreateSupportTicketResponse {
  /** Ticket ID */
  id: string;
  /** Human-readable ticket number */
  ticket_number: string;
  /** Confirmation message */
  message: string;
  /** Estimated response time */
  estimated_response_time: string;
}

// =============================================================================
// Dashboard Summary Types
// =============================================================================

/**
 * Summary statistics for the portal dashboard overview.
 */
export interface PortalDashboardSummary {
  /** Current tenant info */
  tenant: PortalTenantInfo;
  /** Current usage statistics */
  usage: PortalUsageStats;
  /** Current quotas */
  quotas: PortalQuotas;
  /** Number of active API keys */
  active_api_keys: number;
}

// =============================================================================
// Error Response
// =============================================================================

/**
 * Standard error response from the API.
 */
export interface PortalErrorResponse {
  /** Error code/type */
  error: string;
  /** Human-readable error message */
  message: string;
  /** Optional additional details */
  details?: Record<string, unknown>;
}
