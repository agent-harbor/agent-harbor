/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal API Client
 *
 * Provides type-safe methods for tenant users to manage their own resources.
 * All endpoints are scoped to the current tenant based on authentication.
 * Unlike the admin API, portal users cannot access other tenants' data.
 *
 * @see /platform/crates/ah-admin-api/src/lib.rs for the backend API implementation
 */

import type {
  PortalTenantInfo,
  PortalApiKeyListResponse,
  PortalCreateApiKeyRequest,
  PortalCreateApiKeyResponse,
  PortalUsageStats,
  PortalQuotas,
  PortalDashboardSummary,
  CreateSupportTicketRequest,
  CreateSupportTicketResponse,
  PortalErrorResponse,
} from './types';

/**
 * Error class for Portal API errors.
 *
 * Contains structured error information from the API response.
 */
export class PortalApiError extends Error {
  /** HTTP status code */
  public readonly status: number;
  /** Error type/code from API */
  public readonly errorType: string;
  /** Additional error details */
  public readonly details?: Record<string, unknown>;

  constructor(status: number, response: PortalErrorResponse) {
    super(response.message);
    this.name = 'PortalApiError';
    this.status = status;
    this.errorType = response.error;
    // Only assign if details is defined to satisfy exactOptionalPropertyTypes
    if (response.details !== undefined) {
      this.details = response.details;
    }
  }
}

/**
 * A request whose answer from the server never arrived.
 *
 * Such a request may still have reached the server and taken effect, so a
 * caller must not treat it as refused: a create whose answer was lost may
 * have created its key (specs/Design-System/WebUI/portal-and-admin.md
 * PORT-14). The client throws it when:
 *
 * - `fetch` rejects: the connection failed or was lost (a `TypeError`), or
 *   the request was aborted or timed out (an `AbortError` or `TimeoutError`
 *   `DOMException`); see https://fetch.spec.whatwg.org/#fetch-method;
 * - a gateway answers 502 Bad Gateway (it got no valid answer from the
 *   server behind it, https://www.rfc-editor.org/rfc/rfc9110#name-502-bad-gateway)
 *   or 504 Gateway Timeout (the server did not answer it in time,
 *   https://www.rfc-editor.org/rfc/rfc9110#name-504-gateway-timeout). Other
 *   5xx statuses are the server's own answers, and stay `PortalApiError`s;
 * - the server answered with a success status and its body was lost on the
 *   way or cannot be read.
 */
export class PortalNoAnswerError extends Error {
  constructor(cause: unknown, message?: string) {
    super(message ?? (cause instanceof Error ? cause.message : 'The server did not answer.'), {
      cause,
    });
    this.name = 'PortalNoAnswerError';
  }
}

/**
 * A gateway's answers that the server behind it gave none: 502 Bad Gateway
 * (RFC 9110 § 15.6.3) and 504 Gateway Timeout (§ 15.6.5).
 */
const GATEWAY_NO_ANSWER: ReadonlyMap<number, string> = new Map([
  [502, 'The server behind the gateway did not answer.'],
  [504, 'The server did not answer in time.'],
]);

/**
 * Portal API client configuration.
 */
export interface PortalApiClientConfig {
  /** Base URL for the API (defaults to '/portal') */
  baseUrl?: string;
  /** Optional auth token for API requests */
  authToken?: string;
}

/**
 * Creates a Portal API client instance.
 *
 * @param config - Optional configuration for the client
 * @returns Portal API client with typed methods
 *
 * @example
 * ```typescript
 * const client = createPortalApiClient({ baseUrl: '/portal' });
 *
 * // Get tenant info
 * const info = await client.getTenantInfo();
 *
 * // Create an API key
 * const key = await client.createApiKey({
 *   description: 'Production API',
 * });
 * ```
 */
export function createPortalApiClient(config: PortalApiClientConfig = {}) {
  const baseUrl = config.baseUrl ?? '/portal';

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

    // A rejected fetch means no response arrived; tell it apart from an
    // answer the server gave (PortalApiError) — see PortalNoAnswerError.
    let response: Response;
    try {
      response = await fetch(url.toString(), fetchOptions);
    } catch (err) {
      throw new PortalNoAnswerError(err);
    }

    // Handle no-content responses (e.g., DELETE)
    if (response.status === 204) {
      return undefined as T;
    }

    const gatewayNoAnswer = GATEWAY_NO_ANSWER.get(response.status);
    if (gatewayNoAnswer !== undefined) {
      throw new PortalNoAnswerError(new Error(`HTTP ${response.status}`), gatewayNoAnswer);
    }

    let data: unknown;
    try {
      data = await response.json();
    } catch (err) {
      // The server took the request (a success status) but its answer was
      // cut off or is unreadable: the request may have taken effect.
      if (response.ok) throw new PortalNoAnswerError(err);
      throw err;
    }

    if (!response.ok) {
      throw new PortalApiError(response.status, data as PortalErrorResponse);
    }

    return data as T;
  }

  return {
    // =========================================================================
    // Tenant Information (Read-Only)
    // =========================================================================

    /**
     * Get current tenant information.
     *
     * @returns Current tenant's basic info
     */
    async getTenantInfo(): Promise<PortalTenantInfo> {
      return request<PortalTenantInfo>('GET', '/tenant');
    },

    // =========================================================================
    // API Key Operations
    // =========================================================================

    /**
     * List API keys for the current tenant.
     *
     * @returns List of API keys (without plaintext keys)
     */
    async listApiKeys(): Promise<PortalApiKeyListResponse> {
      return request<PortalApiKeyListResponse>('GET', '/api-keys');
    },

    /**
     * Create a new API key for the current tenant.
     *
     * IMPORTANT: The plaintext key is only returned in this response.
     * Store it securely - it cannot be retrieved later.
     *
     * @param data - API key creation request
     * @returns Created API key with plaintext key
     */
    async createApiKey(data: PortalCreateApiKeyRequest): Promise<PortalCreateApiKeyResponse> {
      return request<PortalCreateApiKeyResponse>('POST', '/api-keys', { body: data });
    },

    /**
     * Revoke an API key.
     *
     * Sets the key's is_active flag to false. The key can no longer be used
     * for authentication, but the record is preserved for audit purposes.
     *
     * @param keyId - API key UUID
     */
    async revokeApiKey(keyId: string): Promise<void> {
      await request<undefined>('DELETE', `/api-keys/${encodeURIComponent(keyId)}`);
    },

    // =========================================================================
    // Usage Statistics
    // =========================================================================

    /**
     * Get usage statistics for the current tenant.
     *
     * @returns Usage statistics
     */
    async getUsageStats(): Promise<PortalUsageStats> {
      return request<PortalUsageStats>('GET', '/usage');
    },

    /**
     * Get quota limits for the current tenant.
     *
     * @returns Quota limits
     */
    async getQuotas(): Promise<PortalQuotas> {
      return request<PortalQuotas>('GET', '/quotas');
    },

    // =========================================================================
    // Dashboard Summary
    // =========================================================================

    /**
     * Get dashboard summary for the portal overview page.
     *
     * Fetches tenant info, usage stats, quotas, and API key count in a single call.
     *
     * @returns Dashboard summary
     */
    async getDashboardSummary(): Promise<PortalDashboardSummary> {
      // Fetch all data in parallel
      const [tenant, usage, quotas, apiKeys] = await Promise.all([
        this.getTenantInfo(),
        this.getUsageStats(),
        this.getQuotas(),
        this.listApiKeys(),
      ]);

      // Count active API keys
      const activeApiKeys = apiKeys.keys.filter(key => key.is_active).length;

      return {
        tenant,
        usage,
        quotas,
        active_api_keys: activeApiKeys,
      };
    },

    // =========================================================================
    // Support Tickets
    // =========================================================================

    /**
     * Submit a support ticket.
     *
     * @param data - Support ticket details
     * @returns Ticket confirmation with ticket number
     */
    async submitSupportTicket(
      data: CreateSupportTicketRequest,
    ): Promise<CreateSupportTicketResponse> {
      return request<CreateSupportTicketResponse>('POST', '/support/tickets', { body: data });
    },
  };
}

/**
 * Default portal API client instance.
 *
 * Uses the default configuration with '/portal' base URL.
 * For custom configurations, use createPortalApiClient().
 */
export const portalApiClient = createPortalApiClient();
