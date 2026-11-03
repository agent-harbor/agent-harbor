/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Dashboard Page
 *
 * The main portal dashboard showing key metrics for the current tenant.
 * This is the landing page for /portal.
 */

import { Title } from '@solidjs/meta';
import { PortalDashboard } from '~/components/portal';
import { HostedOnlyRoute } from '~/components/platform/HostedOnlyRoute';

export default function PortalDashboardPage() {
  return (
    <HostedOnlyRoute areaLabel="The tenant portal dashboard">
      <>
        <Title>Dashboard - Agent Harbor Portal</Title>
        <PortalDashboard />
      </>
    </HostedOnlyRoute>
  );
}
