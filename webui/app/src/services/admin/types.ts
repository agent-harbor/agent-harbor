/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * TypeScript types for the Admin API.
 *
 * These types mirror the Rust backend models defined in ah-admin-api/src/models.rs.
 * They are used for type-safe API communication and component props.
 *
 * @see /crates/ah-admin-api/src/models.rs for the canonical type definitions
 */

// =============================================================================
// Tenant Types
// =============================================================================

/**
 * Tenant status enum.
 * Maps to TenantStatus in the Rust backend.
 */
export type TenantStatus = 'active' | 'suspended' | 'deleted';

/**
 * Request to create a new tenant.
 */
export interface CreateTenantRequest {
  /** Display name for the tenant (e.g., "Acme Corporation") */
  name: string;
  /** URL-safe identifier/slug (e.g., "acme-corp"). Must be unique. */
  slug: string;
  /** Optional tenant-specific settings */
  settings?: Record<string, unknown>;
}

/**
 * Request to update an existing tenant.
 * All fields are optional - only provided fields are updated.
 */
export interface UpdateTenantRequest {
  /** Updated display name */
  name?: string;
  /** Updated tenant status */
  status?: TenantStatus;
  /** Updated tenant-specific settings */
  settings?: Record<string, unknown>;
}

/**
 * Tenant details returned by the API.
 */
export interface Tenant {
  /** Tenant UUID */
  id: string;
  /** Display name */
  name: string;
  /** URL-safe slug */
  slug: string;
  /** Tenant status */
  status: TenantStatus;
  /** Tenant-specific settings */
  settings?: Record<string, unknown>;
  /** Creation timestamp (ISO 8601) */
  created_at: string;
  /** Last update timestamp (ISO 8601) */
  updated_at: string;
}

/**
 * Paginated list of tenants.
 */
export interface TenantListResponse {
  /** List of tenants */
  tenants: Tenant[];
  /** Total number of tenants (before pagination) */
  total: number;
  /** Pagination cursor for next page (if available) */
  next_cursor?: string;
}

// =============================================================================
// Quota Types
// =============================================================================

/**
 * Request to update tenant quotas.
 * All fields are optional - only provided fields are updated.
 */
export interface QuotasRequest {
  /** Maximum requests per day (undefined = unlimited) */
  max_requests_per_day?: number;
  /** Maximum storage in bytes (undefined = unlimited) */
  max_storage_bytes?: number;
  /** Maximum concurrent sessions (undefined = unlimited) */
  max_concurrent_sessions?: number;
  /** Maximum number of executors (undefined = unlimited) */
  max_executors?: number;
}

/**
 * Tenant quotas response.
 */
export interface Quotas {
  /** Tenant ID */
  tenant_id: string;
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
// API Key Types
// =============================================================================

/**
 * Request to create a new API key.
 */
export interface CreateApiKeyRequest {
  /** Optional description/name for the API key */
  description?: string;
  /** Optional expiration time (ISO 8601 timestamp) */
  expires_at?: string;
}

/**
 * Response after creating an API key.
 * IMPORTANT: The plaintext key is only returned once during creation.
 */
export interface CreateApiKeyResponse {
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
export interface ApiKey {
  /** API key ID */
  id: string;
  /** Tenant ID this key belongs to */
  tenant_id: string;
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
 * List of API keys.
 */
export interface ApiKeyListResponse {
  /** List of API keys */
  keys: ApiKey[];
  /** Total number of keys */
  total: number;
}

// =============================================================================
// Usage Statistics Types
// =============================================================================

/**
 * Usage statistics for a tenant.
 */
export interface UsageStats {
  /** Tenant ID */
  tenant_id: string;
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

// =============================================================================
// Team Analytics Types
// =============================================================================

/**
 * Time period used to slice team analytics.
 */
export type TeamAnalyticsPeriod = '24h' | '7d' | '30d' | '90d';

/**
 * Team member role values exposed by the admin analytics API.
 */
export type TeamAnalyticsMemberRole = 'admin' | 'developer' | 'viewer';

/**
 * Subscription states exposed by the admin analytics API.
 */
export type TeamAnalyticsSubscriptionStatus = 'active' | 'trialing' | 'past_due' | 'cancelled';

/**
 * Workspace usage row in the team analytics response.
 */
export interface TeamAnalyticsWorkspace {
  id: string;
  name: string;
  repository_count: number;
  active_session_count: number;
  token_count: number;
  member_count: number;
}

/**
 * Team member usage row in the team analytics response.
 */
export interface TeamAnalyticsMember {
  id: string;
  name: string;
  email: string;
  role: TeamAnalyticsMemberRole;
  workspace_ids: string[];
  subscription_ids: string[];
  token_count: number;
  message_count: number;
  lines_of_code: number;
  session_count: number;
  last_active_at?: string;
}

/**
 * Subscription usage row in the team analytics response.
 */
export interface TeamAnalyticsSubscription {
  id: string;
  provider: string;
  plan_name: string;
  status: TeamAnalyticsSubscriptionStatus;
  token_limit?: number;
  tokens_consumed: number;
  renews_at?: string;
}

/**
 * Agent/model usage row in the team analytics response.
 */
export interface TeamAnalyticsAgentModelUsage {
  agent_name: string;
  model_name: string;
  token_count: number;
  session_count: number;
  member_id: string;
  workspace_id: string;
}

/**
 * Conversation recording row in the team analytics response.
 */
export interface TeamAnalyticsConversationRecording {
  id: string;
  member_id: string;
  workspace_id: string;
  title: string;
  agent_name: string;
  model_name: string;
  token_count: number;
  started_at: string;
  duration_seconds: number;
  s3_uri: string;
}

/**
 * Response from GET /admin/team-analytics.
 */
export interface TeamAnalyticsResponse {
  generated_at: string;
  period: TeamAnalyticsPeriod;
  workspaces: TeamAnalyticsWorkspace[];
  members: TeamAnalyticsMember[];
  subscriptions: TeamAnalyticsSubscription[];
  usage_by_agent_model: TeamAnalyticsAgentModelUsage[];
  recordings: TeamAnalyticsConversationRecording[];
}

/**
 * Recording file row nested under a member folder.
 */
export interface TeamRecordingFile {
  id: string;
  workspace_id: string;
  workspace_name: string;
  title: string;
  agent_name: string;
  model_name: string;
  token_count: number;
  started_at: string;
  duration_seconds: number;
  s3_uri: string;
}

/**
 * Member folder in the conversation recordings response.
 */
export interface TeamRecordingMemberFolder {
  member_id: string;
  member_name: string;
  member_email: string;
  role: TeamAnalyticsMemberRole;
  recording_count: number;
  total_tokens: number;
  latest_started_at?: string;
  recordings: TeamRecordingFile[];
}

/**
 * Response from GET /admin/team-analytics/recordings.
 */
export interface TeamRecordingsResponse {
  generated_at: string;
  period: TeamAnalyticsPeriod;
  members: TeamRecordingMemberFolder[];
}

// =============================================================================
// Audit Log Types
// =============================================================================

/**
 * Query parameters for filtering audit logs.
 */
export interface AuditLogQuery {
  /** Filter by tenant ID */
  tenant_id?: string;
  /** Filter by session ID */
  session_id?: string;
  /** Filter by event type */
  event_type?: string;
  /** Filter by path (contains match) */
  path?: string;
  /** Show only denied events */
  denied_only?: boolean;
  /** Start timestamp (Unix seconds) */
  start_time?: number;
  /** End timestamp (Unix seconds) */
  end_time?: number;
  /** Maximum number of results (default: 100, max: 1000) */
  limit?: number;
  /** Number of results to skip (offset) */
  offset?: number;
}

/**
 * Single audit log entry.
 */
export interface AuditLogEntry {
  /** Event ID */
  id: number;
  /** Tenant ID */
  tenant_id: string;
  /** Session ID (if associated with a session) */
  session_id?: string;
  /** Event timestamp (Unix seconds) */
  timestamp: number;
  /** Event type (e.g., "fs_access_decision", "api_call") */
  event_type: string;
  /** File path or resource identifier */
  path: string;
  /** Operation performed */
  operation: string;
  /** Process ID */
  pid: number;
  /** Whether the operation was allowed */
  allowed: boolean;
  /** Reason for decision (especially important for denials) */
  reason?: string;
  /** Additional details */
  details?: Record<string, unknown>;
  /** Creation timestamp (ISO 8601) */
  created_at: string;
}

/**
 * Paginated audit log response.
 */
export interface AuditLogResponse {
  /** List of audit log entries */
  entries: AuditLogEntry[];
  /** Total number of matching entries (before pagination) */
  total: number;
}

// =============================================================================
// Pagination Types
// =============================================================================

/**
 * Generic pagination query parameters.
 */
export interface PaginationQuery {
  /** Cursor for pagination (opaque string from previous response) */
  cursor?: string;
  /** Maximum number of results per page (default: 20, max: 100) */
  limit?: number;
}

// =============================================================================
// Error Response
// =============================================================================

/**
 * Standard error response from the API.
 */
export interface ErrorResponse {
  /** Error code/type */
  error: string;
  /** Human-readable error message */
  message: string;
  /** Optional additional details */
  details?: Record<string, unknown>;
}

// =============================================================================
// Dashboard Summary Types
// =============================================================================

/**
 * Summary statistics for the admin dashboard overview.
 */
export interface DashboardSummary {
  /** Total number of active tenants */
  total_active_tenants: number;
  /** Total number of suspended tenants */
  total_suspended_tenants: number;
  /** Total number of active sessions across all tenants */
  total_active_sessions: number;
  /** Total API requests today across all tenants */
  total_requests_today: number;
  /** Total storage used across all tenants (bytes) */
  total_storage_bytes: number;
}
