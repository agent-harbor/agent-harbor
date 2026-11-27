/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The tenant portal's stand-in API (WTA-AREQ10): one tenant's dashboard,
 * usage and quotas, its API keys (kept in memory, so a key created or
 * revoked in a story shows) and a support desk that answers every ticket.
 */

import type { PortalApi } from '../services/portal/context';
import type {
  PortalApiKey,
  PortalApiKeyListResponse,
  PortalDashboardSummary,
} from '../services/portal/types';

export const STAND_IN_PORTAL_DASHBOARD: PortalDashboardSummary = {
  tenant: {
    id: 'a1b2c3d4-0000-0000-0000-000000000001',
    name: 'Acme Corporation',
    slug: 'acme-corp',
    created_at: '2025-11-01T10:00:00Z',
  },
  usage: {
    requests_today: 1247,
    storage_bytes_used: 536870912,
    active_sessions: 3,
    executor_count: 5,
    computed_at: '2026-01-26T10:00:00Z',
  },
  quotas: {
    max_requests_per_day: 10000,
    max_storage_bytes: 5368709120,
    max_concurrent_sessions: 10,
    max_executors: 20,
  },
  active_api_keys: 4,
};

export const STAND_IN_PORTAL_API_KEYS: PortalApiKeyListResponse = {
  keys: [
    {
      id: 'key-001',
      description: 'Production API',
      key_prefix: 'ah_prod_',
      is_active: true,
      created_at: '2026-01-10T08:00:00Z',
      last_used_at: '2026-01-26T09:30:00Z',
    },
    {
      id: 'key-002',
      description: 'CI/CD Pipeline',
      key_prefix: 'ah_ci_pi',
      is_active: true,
      expires_at: '2026-06-01T00:00:00Z',
      created_at: '2025-12-20T14:00:00Z',
      last_used_at: '2026-01-25T18:00:00Z',
    },
    {
      id: 'key-003',
      description: 'Development (old)',
      key_prefix: 'ah_dev_o',
      is_active: false,
      created_at: '2025-09-01T10:00:00Z',
    },
  ],
  total: 3,
};

const NOW = '2026-01-26T10:00:00Z';

export interface StandInPortalOptions {
  /** The tenant's API keys (default: {@link STAND_IN_PORTAL_API_KEYS}). */
  apiKeys?: PortalApiKey[];
  /** The key list read: `pending` never answers, `fails` rejects. */
  listApiKeys?: 'pending' | 'fails';
}

export function createStandInPortalApi(options: StandInPortalOptions = {}): PortalApi {
  let keys: PortalApiKey[] = structuredClone(options.apiKeys ?? STAND_IN_PORTAL_API_KEYS.keys);
  return {
    getDashboardSummary: async () => ({
      ...STAND_IN_PORTAL_DASHBOARD,
      active_api_keys: keys.filter(k => k.is_active).length,
    }),
    getUsageStats: async () => STAND_IN_PORTAL_DASHBOARD.usage,
    getQuotas: async () => STAND_IN_PORTAL_DASHBOARD.quotas,
    listApiKeys: async () => {
      if (options.listApiKeys === 'pending') return new Promise<never>(() => undefined);
      if (options.listApiKeys === 'fails') throw new Error('The portal API is unavailable.');
      return { keys, total: keys.length };
    },
    createApiKey: async data => {
      const id = `key-${String(keys.length + 1).padStart(3, '0')}`;
      keys = [
        ...keys,
        {
          id,
          key_prefix: 'ah_new__',
          is_active: true,
          created_at: NOW,
          ...(data.description ? { description: data.description } : {}),
          ...(data.expires_at ? { expires_at: data.expires_at } : {}),
        },
      ];
      return {
        id,
        key: 'ah_new__stand_in_secret',
        created_at: NOW,
        ...(data.description ? { description: data.description } : {}),
        ...(data.expires_at ? { expires_at: data.expires_at } : {}),
      };
    },
    revokeApiKey: async keyId => {
      keys = keys.map(k => (k.id === keyId ? { ...k, is_active: false } : k));
    },
    submitSupportTicket: async () => ({
      id: 'ticket-1',
      ticket_number: 'AH-1042',
      message: 'Your ticket was received.',
      estimated_response_time: '1 business day',
    }),
  };
}
