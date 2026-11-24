/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the admin and portal pages: the production page
 * components over fixture data, in the stand-in admin/portal layouts. (The
 * app pages have their own production-ViewModel stories under Pages/.)
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { AdminPageLayout, PortalPageLayout } from './portal-admin-layouts';

// Admin/portal components
import { TenantList } from '../components/admin/TenantList';
import { AuditLogViewer } from '../components/admin/AuditLogViewer';
import { PortalDashboard } from '../components/portal/PortalDashboard';
import { PortalDocs } from '../components/portal/PortalDocs';
import type { TenantListResponse, AuditLogResponse } from '../services/admin/types';
import type { PortalDashboardSummary } from '../services/portal/types';
import { SupportTicketForm } from '../components/portal/SupportTicketForm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

// =============================================================================
// Mock data for admin/portal pages (prevents real API calls in Storybook)
// =============================================================================

const mockTenantListData: TenantListResponse = {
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

const mockAuditLogData: AuditLogResponse = {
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

const mockPortalDashboardData: PortalDashboardSummary = {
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

// =============================================================================
// Storybook configuration
// =============================================================================

const PageStoryComponent = () => null;

export default {
  title: 'Pages',
  component: PageStoryComponent,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PageStoryComponent>;

type Story = StoryObj<typeof PageStoryComponent>;

// =============================================================================
// Admin Stories
// =============================================================================

/** Admin dashboard overview page. */
export const AdminDashboardPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Dashboard">
      <div class="space-y-6">
        <div>
          <h2 class="text-xl font-semibold text-heading">Dashboard</h2>
          <p class="mt-1 text-sm text-secondary">Overview of your Agent Harbor deployment.</p>
        </div>
        <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-8 text-center`}>
          <p class="text-secondary">No deployment data yet.</p>
          <p class="text-xs text-muted mt-2">
            Tenant counts, session metrics and quick actions appear here.
          </p>
        </div>
      </div>
    </AdminPageLayout>
  ),
};

/** Admin tenant list page. */
export const AdminTenantsPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Tenants">
      <div class="space-y-6">
        <div>
          <h2 class="text-xl font-semibold text-heading">Tenants</h2>
          <p class="mt-1 text-sm text-secondary">
            Manage tenant organizations and their configurations.
          </p>
        </div>
        <TenantList initialData={mockTenantListData} />
      </div>
    </AdminPageLayout>
  ),
};

/** Admin audit logs page. */
export const AdminAuditLogsPage: Story = {
  render: () => (
    <AdminPageLayout activeNav="Audit Logs">
      <AuditLogViewer initialData={mockAuditLogData} />
    </AdminPageLayout>
  ),
};

// =============================================================================
// Portal Stories
// =============================================================================

/** Portal dashboard page. */
export const PortalDashboardPage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Dashboard">
      <PortalDashboard initialData={mockPortalDashboardData} />
    </PortalPageLayout>
  ),
};

/** Portal API documentation page. */
export const PortalDocsPage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Documentation">
      <PortalDocs />
    </PortalPageLayout>
  ),
};

/** Portal support ticket form page. */
export const PortalSupportPage: Story = {
  render: () => (
    <PortalPageLayout activeNav="Support">
      <SupportTicketForm />
    </PortalPageLayout>
  ),
};
