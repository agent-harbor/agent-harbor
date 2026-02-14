/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Usage Page
 *
 * Displays usage statistics and quota information for the current tenant.
 * Shows graphs and metrics to help tenants monitor their resource consumption.
 */

import { Title } from '@solidjs/meta';
import { PortalUsageChart } from '~/components/portal';

export default function PortalUsagePage() {
  return (
    <>
      <Title>Usage - Agent Harbor Portal</Title>
      <div class="space-y-6">
        <div>
          <h1 class="text-2xl font-bold text-gray-900">Usage Statistics</h1>
          <p class="mt-1 text-sm text-gray-500">
            Monitor your resource usage and quota consumption.
          </p>
        </div>
        <PortalUsageChart />
      </div>
    </>
  );
}
