/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tenant portal page stories (WTA-AREQ5): each renders the production page
 * View the `/portal` routes render, in the portal layout's frame (the app
 * shell and the section tabs, `portal-admin-layouts.tsx`) over the stand-in
 * portal API (`stand-ins/portal.ts`) on a hosted deployment.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { PortalApiKeysPageView } from '../../pages/portal/PortalApiKeysPageView';
import { PortalDashboardPageView } from '../../pages/portal/PortalDashboardPageView';
import { PortalDocsPageView } from '../../pages/portal/PortalDocsPageView';
import { PortalSupportPageView } from '../../pages/portal/PortalSupportPageView';
import { PortalPageLayout } from '../portal-admin-layouts';

const meta = {
  title: 'Pages/Portal',
  component: PortalDashboardPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PortalDashboardPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The tenant's usage, quotas and API keys at a glance. */
export const Dashboard: Story = {
  render: () => (
    <PortalPageLayout activeNav="Dashboard">
      <PortalDashboardPageView />
    </PortalPageLayout>
  ),
};

/** The API keys: two active, one revoked; Create key opens its dialog. */
export const ApiKeys: Story = {
  render: () => (
    <PortalPageLayout activeNav="API Keys">
      <PortalApiKeysPageView />
    </PortalPageLayout>
  ),
};

/** The API documentation. */
export const Documentation: Story = {
  render: () => (
    <PortalPageLayout activeNav="Documentation">
      <PortalDocsPageView />
    </PortalPageLayout>
  ),
};

/** The support ticket form. */
export const Support: Story = {
  render: () => (
    <PortalPageLayout activeNav="Support">
      <PortalSupportPageView />
    </PortalPageLayout>
  ),
};
