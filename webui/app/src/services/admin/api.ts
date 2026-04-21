/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin API Client
 *
 * Provides type-safe methods for communicating with the Admin API endpoints.
 * All methods return Promises that resolve to typed responses or throw
 * errors with structured error information.
 *
 * @see /crates/ah-admin-api/src/lib.rs for the backend API implementation
 */

import type {
  Tenant,
  TenantListResponse,
  CreateTenantRequest,
  UpdateTenantRequest,
  Quotas,
  QuotasRequest,
  ApiKeyListResponse,
  CreateApiKeyRequest,
  CreateApiKeyResponse,
  UsageStats,
  AuditLogResponse,
  AuditLogQuery,
  PaginationQuery,
  ErrorResponse,
  DashboardSummary,
  TeamAnalyticsPeriod,
  TeamAnalyticsResponse,
  TeamRecordingsResponse,
} from './types';

/**
 * Error class for Admin API errors.
 *
 * Contains structured error information from the API response.
 */
export class AdminApiError extends Error {
  /** HTTP status code */
  public readonly status: number;
  /** Error type/code from API */
  public readonly errorType: string;
  /** Additional error details */
  public readonly details?: Record<string, unknown>;

  constructor(status: number, response: ErrorResponse) {
    super(response.message);
    this.name = 'AdminApiError';
    this.status = status;
    this.errorType = response.error;
    // Only assign if details is defined to satisfy exactOptionalPropertyTypes
    if (response.details !== undefined) {
      this.details = response.details;
    }
  }
}

/**
 * Admin API client configuration.
 */
export interface AdminApiClientConfig {
  /** Base URL for the API (defaults to '/admin') */
  baseUrl?: string;
  /** Optional auth token for API requests */
  authToken?: string;
}

/**
 * Creates an Admin API client instance.
 *
 * @param config - Optional configuration for the client
 * @returns Admin API client with typed methods
 *
 * @example
 * ```typescript
 * const client = createAdminApiClient({ baseUrl: '/admin' });
 *
 * // List tenants
 * const { tenants, total } = await client.listTenants({ limit: 20 });
 *
 * // Create a new tenant
 * const tenant = await client.createTenant({
 *   name: 'Acme Corp',
 *   slug: 'acme-corp',
 * });
 * ```
 */
export function createAdminApiClient(config: AdminApiClientConfig = {}) {
  const baseUrl = config.baseUrl ?? '/admin';

  /**
   * Helper to make API requests with proper error handling.
   */
  async function request<T>(
    method: string,
    path: string,
    options: {
      body?: unknown;
      query?: Record<string, string | number | boolean | undefined>;
    } = {},
  ): Promise<T> {
    // Guard against SSR: window is not available on the server.
    // Admin API calls are client-only; during SSR the caller should
    // catch the error or avoid invoking the client altogether.
    if (typeof window === 'undefined') {
      throw new Error('Admin API client cannot be used during SSR');
    }

    const url = new URL(path, window.location.origin);
    url.pathname = `${baseUrl}${path}`;

    // Add query parameters
    if (options.query) {
      Object.entries(options.query).forEach(([key, value]) => {
        if (value !== undefined) {
          url.searchParams.set(key, String(value));
        }
      });
    }

    const headers: HeadersInit = {
      'Content-Type': 'application/json',
    };

    if (config.authToken) {
      headers['Authorization'] = `Bearer ${config.authToken}`;
    }

    // Use null instead of undefined for body when not provided (exactOptionalPropertyTypes)
    const fetchOptions: RequestInit = {
      method,
      headers,
    };
    if (options.body) {
      fetchOptions.body = JSON.stringify(options.body);
    }

    const response = await fetch(url.toString(), fetchOptions);

    // Handle no-content responses (e.g., DELETE)
    if (response.status === 204) {
      return undefined as T;
    }

    const data = await response.json();

    if (!response.ok) {
      throw new AdminApiError(response.status, data as ErrorResponse);
    }

    return data as T;
  }

  return {
    // =========================================================================
    // Tenant Operations
    // =========================================================================

    /**
     * List all tenants (paginated).
     *
     * @param pagination - Optional pagination parameters
     * @returns Paginated list of tenants
     */
    async listTenants(pagination?: PaginationQuery): Promise<TenantListResponse> {
      return request<TenantListResponse>('GET', '/tenants', {
        query: {
          cursor: pagination?.cursor,
          limit: pagination?.limit,
        },
      });
    },

    /**
     * Get a specific tenant by ID.
     *
     * @param id - Tenant UUID
     * @returns Tenant details
     * @throws AdminApiError if tenant not found (404)
     */
    async getTenant(id: string): Promise<Tenant> {
      return request<Tenant>('GET', `/tenants/${encodeURIComponent(id)}`);
    },

    /**
     * Create a new tenant.
     *
     * @param data - Tenant creation request
     * @returns Created tenant
     * @throws AdminApiError if validation fails (400) or slug exists (409)
     */
    async createTenant(data: CreateTenantRequest): Promise<Tenant> {
      return request<Tenant>('POST', '/tenants', { body: data });
    },

    /**
     * Update an existing tenant.
     *
     * @param id - Tenant UUID
     * @param data - Fields to update
     * @returns Updated tenant
     * @throws AdminApiError if tenant not found (404) or validation fails (400)
     */
    async updateTenant(id: string, data: UpdateTenantRequest): Promise<Tenant> {
      return request<Tenant>('PUT', `/tenants/${encodeURIComponent(id)}`, { body: data });
    },

    /**
     * Soft-delete a tenant.
     *
     * Sets the tenant status to 'deleted'. The tenant data is preserved
     * for audit purposes but the tenant cannot access the system.
     *
     * @param id - Tenant UUID
     * @throws AdminApiError if tenant not found (404)
     */
    async deleteTenant(id: string): Promise<void> {
      await request<undefined>('DELETE', `/tenants/${encodeURIComponent(id)}`);
    },

    // =========================================================================
    // Quota Operations
    // =========================================================================

    /**
     * Get tenant quotas.
     *
     * @param tenantId - Tenant UUID
     * @returns Tenant quotas
     * @throws AdminApiError if tenant not found (404)
     */
    async getQuotas(tenantId: string): Promise<Quotas> {
      return request<Quotas>('GET', `/tenants/${encodeURIComponent(tenantId)}/quotas`);
    },

    /**
     * Update tenant quotas.
     *
     * Only provided quota fields are updated. Omitted fields are left unchanged.
     *
     * @param tenantId - Tenant UUID
     * @param data - Quota updates
     * @returns Updated quotas
     * @throws AdminApiError if tenant not found (404) or validation fails (400)
     */
    async updateQuotas(tenantId: string, data: QuotasRequest): Promise<Quotas> {
      return request<Quotas>('PUT', `/tenants/${encodeURIComponent(tenantId)}/quotas`, {
        body: data,
      });
    },

    // =========================================================================
    // API Key Operations
    // =========================================================================

    /**
     * List API keys for a tenant.
     *
     * @param tenantId - Tenant UUID
     * @returns List of API keys (without plaintext keys)
     * @throws AdminApiError if tenant not found (404)
     */
    async listApiKeys(tenantId: string): Promise<ApiKeyListResponse> {
      return request<ApiKeyListResponse>(
        'GET',
        `/tenants/${encodeURIComponent(tenantId)}/api-keys`,
      );
    },

    /**
     * Create a new API key for a tenant.
     *
     * IMPORTANT: The plaintext key is only returned in this response.
     * Store it securely - it cannot be retrieved later.
     *
     * @param tenantId - Tenant UUID
     * @param data - API key creation request
     * @returns Created API key with plaintext key
     * @throws AdminApiError if tenant not found (404)
     */
    async createApiKey(tenantId: string, data: CreateApiKeyRequest): Promise<CreateApiKeyResponse> {
      return request<CreateApiKeyResponse>(
        'POST',
        `/tenants/${encodeURIComponent(tenantId)}/api-keys`,
        { body: data },
      );
    },

    /**
     * Revoke an API key.
     *
     * Sets the key's is_active flag to false. The key can no longer be used
     * for authentication, but the record is preserved for audit purposes.
     *
     * @param tenantId - Tenant UUID
     * @param keyId - API key UUID
     * @throws AdminApiError if tenant or key not found (404)
     */
    async revokeApiKey(tenantId: string, keyId: string): Promise<void> {
      await request<undefined>(
        'DELETE',
        `/tenants/${encodeURIComponent(tenantId)}/api-keys/${encodeURIComponent(keyId)}`,
      );
    },

    // =========================================================================
    // Usage Statistics
    // =========================================================================

    /**
     * Get usage statistics for a tenant.
     *
     * @param tenantId - Tenant UUID
     * @returns Usage statistics
     * @throws AdminApiError if tenant not found (404)
     */
    async getUsageStats(tenantId: string): Promise<UsageStats> {
      return request<UsageStats>('GET', `/tenants/${encodeURIComponent(tenantId)}/usage`);
    },

    // =========================================================================
    // Team Analytics
    // =========================================================================

    /**
     * Get team-wide analytics for workspaces, members, subscriptions, and agent usage.
     *
     * @param period - Time period slicer for analytics aggregation
     * @returns Team analytics snapshot
     */
    async getTeamAnalytics(period?: TeamAnalyticsPeriod): Promise<TeamAnalyticsResponse> {
      return request<TeamAnalyticsResponse>('GET', '/team-analytics', {
        query: { period },
      });
    },

    /**
     * Get conversation recording folders grouped by team member.
     *
     * @param period - Time period slicer for recording index aggregation
     * @returns Member folder recording index
     */
    async getTeamAnalyticsRecordings(
      period?: TeamAnalyticsPeriod,
    ): Promise<TeamRecordingsResponse> {
      return request<TeamRecordingsResponse>('GET', '/team-analytics/recordings', {
        query: { period },
      });
    },

    // =========================================================================
    // Audit Logs
    // =========================================================================

    /**
     * Query audit logs with filtering.
     *
     * @param query - Filter and pagination parameters
     * @returns Paginated audit log entries
     */
    async queryAuditLogs(query?: AuditLogQuery): Promise<AuditLogResponse> {
      return request<AuditLogResponse>('GET', '/audit-logs', {
        query: {
          tenant_id: query?.tenant_id,
          session_id: query?.session_id,
          event_type: query?.event_type,
          path: query?.path,
          denied_only: query?.denied_only,
          start_time: query?.start_time,
          end_time: query?.end_time,
          limit: query?.limit,
          offset: query?.offset,
        },
      });
    },

    // =========================================================================
    // Dashboard Summary
    // =========================================================================

    /**
     * Get dashboard summary statistics.
     *
     * This is a convenience method that aggregates data from multiple endpoints.
     * In a production implementation, this would be a dedicated backend endpoint.
     *
     * @returns Dashboard summary statistics
     */
    async getDashboardSummary(): Promise<DashboardSummary> {
      // Fetch tenants to count by status
      const tenantsResponse = await this.listTenants({ limit: 100 });

      let totalActivetenants = 0;
      let totalSuspendedTenants = 0;
      let totalActiveSessions = 0;
      let totalRequestsToday = 0;
      let totalStorageBytes = 0;

      for (const tenant of tenantsResponse.tenants) {
        if (tenant.status === 'active') {
          totalActivetenants++;
        } else if (tenant.status === 'suspended') {
          totalSuspendedTenants++;
        }

        // Fetch usage stats for each active tenant
        if (tenant.status === 'active') {
          try {
            const usage = await this.getUsageStats(tenant.id);
            totalActiveSessions += usage.active_sessions;
            totalRequestsToday += usage.requests_today;
            totalStorageBytes += usage.storage_bytes_used;
          } catch {
            // Ignore errors for individual tenants
          }
        }
      }

      return {
        total_active_tenants: totalActivetenants,
        total_suspended_tenants: totalSuspendedTenants,
        total_active_sessions: totalActiveSessions,
        total_requests_today: totalRequestsToday,
        total_storage_bytes: totalStorageBytes,
      };
    },
  };
}

/**
 * Default admin API client instance.
 *
 * Uses the default configuration with '/admin' base URL.
 * For custom configurations, use createAdminApiClient().
 */
export const adminApiClient = createAdminApiClient();
