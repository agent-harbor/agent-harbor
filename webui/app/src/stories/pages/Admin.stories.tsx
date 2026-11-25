/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Admin plane page stories (WTA-AREQ5): each renders the production page View
 * the `/admin` routes render, in the admin layout's frame (the app shell and
 * the section tabs, `portal-admin-layouts.tsx`) over the stand-in admin API
 * (`stand-ins/admin.ts`) on a hosted deployment. The customer, fleet and
 * revenue pages are the platform's, through the platform-contract seam: in a
 * checkout without the platform submodule they show the contract's notice.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { AdminDashboardPageView } from '../../pages/admin/AdminDashboardPageView';
import { createAdminDashboardPageVM } from '../../pages/admin/admin-dashboard-page-vm';
import { AuditLogsPageView } from '../../pages/admin/AuditLogsPageView';
import { CustomerDetailPageView } from '../../pages/admin/CustomerDetailPageView';
import { CreateTenantPageView } from '../../pages/admin/CreateTenantPageView';
import { createCreateTenantPageVM } from '../../pages/admin/create-tenant-page-vm';
import { CustomersPageView } from '../../pages/admin/CustomersPageView';
import { ExecutorFleetPageView } from '../../pages/admin/ExecutorFleetPageView';
import { RevenuePageView } from '../../pages/admin/RevenuePageView';
import { TenantDetailPageView } from '../../pages/admin/TenantDetailPageView';
import { TenantSectionPageView } from '../../pages/admin/TenantSectionPageView';
import {
  createTenantSectionPageVM,
  type TenantSection,
} from '../../pages/admin/tenant-section-page-vm';
import { TenantsPageView } from '../../pages/admin/TenantsPageView';
import { standInServices } from '../../stand-ins';
import {
  STAND_IN_TENANTS,
  createStandInAdminApi,
  createStandInAdminPlatformApi,
} from '../../stand-ins/admin';
import { AdminPageLayout } from '../portal-admin-layouts';

const meta = {
  title: 'Pages/Admin',
  component: AdminDashboardPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof AdminDashboardPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The deployment overview: summary figures, recent tenants, quick actions. */
export const Dashboard: Story = {
  render: () => (
    <AdminPageLayout activeNav="Dashboard">
      <AdminDashboardPageView
        vm={createAdminDashboardPageVM(standInServices(createStandInAdminApi()))}
      />
    </AdminPageLayout>
  ),
};

/** The tenant organizations, one suspended. */
export const Tenants: Story = {
  render: () => (
    <AdminPageLayout activeNav="Tenants">
      <TenantsPageView onTenantSelect={() => undefined} />
    </AdminPageLayout>
  ),
};

/** The audit log: file-system decisions and API calls, one denied. */
export const AuditLogs: Story = {
  render: () => (
    <AdminPageLayout activeNav="Audit Logs">
      <AuditLogsPageView />
    </AdminPageLayout>
  ),
};

/** The customer organizations: plans, seats, revenue, one suspended. */
export const Customers: Story = {
  render: () => (
    <AdminPageLayout activeNav="Customers">
      <CustomersPageView api={standInServices(createStandInAdminPlatformApi())} />
    </AdminPageLayout>
  ),
};

/** One customer: Acme's members, its team subscription and two invoices. */
export const CustomerDetail: Story = {
  render: () => (
    <AdminPageLayout activeNav="Customers">
      <CustomerDetailPageView
        api={standInServices(createStandInAdminPlatformApi())}
        orgId="org-1"
      />
    </AdminPageLayout>
  ),
};

/** Every customer's executors: five machines across three regions, one offline. */
export const ExecutorFleet: Story = {
  render: () => (
    <AdminPageLayout activeNav="Executors">
      <ExecutorFleetPageView api={standInServices(createStandInAdminPlatformApi())} />
    </AdminPageLayout>
  ),
};

/** The revenue dashboard: the four customers' seats and executor spend. */
export const Revenue: Story = {
  render: () => (
    <AdminPageLayout activeNav="Revenue">
      <RevenuePageView api={standInServices(createStandInAdminPlatformApi())} />
    </AdminPageLayout>
  ),
};

const ACME = STAND_IN_TENANTS.tenants[0]!.id;

/** One tenant: Acme's details and the links to its quotas, keys and usage. */
export const TenantDetail: Story = {
  render: () => (
    <AdminPageLayout activeNav="Tenants">
      <TenantDetailPageView tenantId={ACME} />
    </AdminPageLayout>
  ),
};

function tenantSection(section: TenantSection) {
  const vm = createTenantSectionPageVM(standInServices(createStandInAdminApi()), {
    tenantId: () => ACME,
    section,
  });
  return (
    <AdminPageLayout activeNav="Tenants">
      <TenantSectionPageView vm={vm} />
    </AdminPageLayout>
  );
}

/** Acme's API keys: list, create, revoke. */
export const TenantApiKeys: Story = { render: () => tenantSection('api-keys') };

/** Acme's quotas: requests per day, storage, sessions. */
export const TenantQuotas: Story = { render: () => tenantSection('quotas') };

/** Acme's usage against its quotas. */
export const TenantUsage: Story = { render: () => tenantSection('usage') };

function createTenant() {
  const vm = createCreateTenantPageVM(standInServices(createStandInAdminApi()), {
    navigate: () => undefined,
  });
  return (
    <AdminPageLayout activeNav="Tenants">
      <CreateTenantPageView vm={vm} />
    </AdminPageLayout>
  );
}

/** The create-tenant form, empty. */
export const CreateTenant: Story = { render: () => createTenant() };

/** A slug that is taken: the server refuses and the form says so. */
export const CreateTenantSlugTaken: Story = {
  render: () => createTenant(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByLabelText(/Organization Name/), 'Acme Corp');
    await userEvent.click(canvas.getByRole('button', { name: 'Create Tenant' }));
    await expect(await canvas.findByRole('alert')).toHaveTextContent(
      'A tenant with slug "acme-corp" already exists',
    );
  },
};
