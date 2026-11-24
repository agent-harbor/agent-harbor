/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin plane's stand-in API (WTA-AREQ10): three tenants (one
 * suspended), their audit log, quotas, usage and API keys, kept in memory so
 * a story's edits (a status change, a key created or revoked) show.
 */

import type { AdminApi } from '../services/admin/context';
import type {
  ApiKey,
  AuditLogResponse,
  Quotas,
  Tenant,
  TenantListResponse,
} from '../services/admin/types';

export const STAND_IN_TENANTS: TenantListResponse = {
  tenants: [
    {
      id: 'a1b2c3d4-0000-0000-0000-000000000001',
      name: 'Acme Corporation',
      slug: 'acme-corp',
      status: 'active',
      created_at: '2025-11-01T10:00:00Z',
      updated_at: '2026-01-20T15:30:00Z',
    },
    {
      id: 'a1b2c3d4-0000-0000-0000-000000000002',
      name: 'Globex Industries',
      slug: 'globex',
      status: 'active',
      created_at: '2025-12-15T08:00:00Z',
      updated_at: '2026-01-18T12:00:00Z',
    },
    {
      id: 'a1b2c3d4-0000-0000-0000-000000000003',
      name: 'Initech',
      slug: 'initech',
      status: 'suspended',
      created_at: '2025-10-01T09:00:00Z',
      updated_at: '2026-01-10T11:00:00Z',
    },
  ],
  total: 3,
};

export const STAND_IN_AUDIT_LOG: AuditLogResponse = {
  entries: [
    {
      id: 1,
      tenant_id: 'a1b2c3d4-0000-0000-0000-000000000001',
      session_id: 'sess-001',
      timestamp: 1706270400,
      event_type: 'fs_access_decision',
      path: '/workspace/src/auth/oauth2.ts',
      operation: 'read',
      pid: 12345,
      allowed: true,
      created_at: '2026-01-26T10:00:00Z',
    },
    {
      id: 2,
      tenant_id: 'a1b2c3d4-0000-0000-0000-000000000001',
      timestamp: 1706270460,
      event_type: 'api_call',
      path: '/api/v1/sessions',
      operation: 'POST',
      pid: 12346,
      allowed: true,
      created_at: '2026-01-26T10:01:00Z',
    },
    {
      id: 3,
      tenant_id: 'a1b2c3d4-0000-0000-0000-000000000002',
      session_id: 'sess-002',
      timestamp: 1706270520,
      event_type: 'fs_access_decision',
      path: '/etc/passwd',
      operation: 'read',
      pid: 12347,
      allowed: false,
      reason: 'Path outside allowed workspace',
      created_at: '2026-01-26T10:02:00Z',
    },
  ],
  total: 3,
};

const NOW = '2026-01-26T10:00:00Z';

export function createStandInAdminApi(): AdminApi {
  let tenants: Tenant[] = structuredClone(STAND_IN_TENANTS.tenants);
  const quotas = new Map<string, Quotas>();
  const keys = new Map<string, ApiKey[]>();
  const find = (id: string) => {
    const tenant = tenants.find(t => t.id === id);
    if (!tenant) throw new Error(`No tenant ${id} in the stand-in`);
    return tenant;
  };
  return {
    getDashboardSummary: async () => ({
      total_active_tenants: tenants.filter(t => t.status === 'active').length,
      total_suspended_tenants: tenants.filter(t => t.status === 'suspended').length,
      total_active_sessions: 7,
      total_requests_today: 3812,
      total_storage_bytes: 1_610_612_736,
    }),
    listTenants: async pagination => ({
      tenants: tenants.slice(0, pagination?.limit ?? tenants.length),
      total: tenants.length,
    }),
    getTenant: async id => find(id),
    createTenant: async data => {
      const tenant: Tenant = {
        id: `tenant-${tenants.length + 1}`,
        name: data.name,
        slug: data.slug,
        status: 'active',
        ...(data.settings ? { settings: data.settings } : {}),
        created_at: NOW,
        updated_at: NOW,
      };
      tenants = [...tenants, tenant];
      return tenant;
    },
    updateTenant: async (id, data) => {
      const next = { ...find(id), ...data, updated_at: NOW } as Tenant;
      tenants = tenants.map(t => (t.id === id ? next : t));
      return next;
    },
    deleteTenant: async id => {
      tenants = tenants.filter(t => t.id !== id);
    },
    getQuotas: async tenantId =>
      quotas.get(tenantId) ?? {
        tenant_id: tenantId,
        max_requests_per_day: 10000,
        max_storage_bytes: 5_368_709_120,
        max_concurrent_sessions: 10,
        max_executors: 20,
      },
    updateQuotas: async (tenantId, data) => {
      const next = { tenant_id: tenantId, ...data };
      quotas.set(tenantId, next);
      return next;
    },
    getUsageStats: async tenantId => ({
      tenant_id: tenantId,
      requests_today: 1247,
      storage_bytes_used: 536_870_912,
      active_sessions: 3,
      executor_count: 5,
      computed_at: NOW,
    }),
    listApiKeys: async tenantId => {
      const list = keys.get(tenantId) ?? [];
      return { keys: list, total: list.length };
    },
    createApiKey: async (tenantId, data) => {
      const id = `key-${(keys.get(tenantId)?.length ?? 0) + 1}`;
      const key: ApiKey = {
        id,
        tenant_id: tenantId,
        key_prefix: 'ah_live_',
        is_active: true,
        created_at: NOW,
        ...(data.description ? { description: data.description } : {}),
        ...(data.expires_at ? { expires_at: data.expires_at } : {}),
      };
      keys.set(tenantId, [...(keys.get(tenantId) ?? []), key]);
      return {
        id,
        key: 'ah_live_stand_in_secret',
        created_at: NOW,
        ...(data.description ? { description: data.description } : {}),
        ...(data.expires_at ? { expires_at: data.expires_at } : {}),
      };
    },
    revokeApiKey: async (tenantId, keyId) => {
      keys.set(
        tenantId,
        (keys.get(tenantId) ?? []).map(k => (k.id === keyId ? { ...k, is_active: false } : k)),
      );
    },
    queryAuditLogs: async () => STAND_IN_AUDIT_LOG,
  };
}
