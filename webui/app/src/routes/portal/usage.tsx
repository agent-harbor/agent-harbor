/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Usage page (thin route shell, M9).
 *
 * Two modes, selected by the platform `billing` capability:
 *
 *   - COMMERCIAL (billing capability enabled): renders the real, billing-aware
 *     `EnhancedUsagePage` from the platform submodule via the
 *     `@agent-harbor/platform-contract/usage` seam — seat + executor charts,
 *     per-machine-class / per-project / per-member breakdowns, and CSV export.
 *     The shell injects the `apiClient` + the org id resolved from the platform
 *     context; all usage logic (parallel load, chart geometry, CSV/export
 *     formatting) lives in the commercial component + its viewmodel.
 *
 *   - LOCAL / OSS (no billing capability): renders the existing CORE usage view
 *     (`PortalUsageChart` — quota progress bars + stat cards). No platform charts
 *     or billing-aware breakdowns are shown; the enhanced component is never
 *     mounted (and, in the submodule-ABSENT build, the seam resolves to the
 *     contract stub, which is also never rendered).
 *
 * This mirrors the M8 billing route-shell idiom; the only difference is that the
 * non-platform fallback here is the functional core usage view rather than an
 * UpgradeCTA, because basic usage IS available in local mode.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { EnhancedUsagePage } from '@agent-harbor/platform-contract/usage';
import { PortalUsageChart } from '~/components/portal';
import { apiClient } from '~/lib/api';
import { usePlatform } from '~/contexts/PlatformContext';
import { HostedOnlyRoute } from '~/components/platform/HostedOnlyRoute';

/** Local/OSS core usage view: quota progress bars + stat cards. */
function CoreUsageView() {
  return (
    <div class="space-y-6" data-testid="core-usage-view">
      <div>
        <h1 class="text-2xl font-bold text-heading">Usage Statistics</h1>
        <p class="mt-1 text-sm text-secondary">
          Monitor your resource usage and quota consumption.
        </p>
      </div>
      <PortalUsageChart />
    </div>
  );
}

/** Commercial enhanced page: injects apiClient + resolved org via the seam. */
function EnhancedUsageContent() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-5xl px-4 py-8" data-testid="usage-no-org">
          <h1 class="font-mono text-2xl font-bold text-primary">Usage Statistics</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <EnhancedUsagePage api={apiClient} orgId={orgId()} />
    </Show>
  );
}

export default function PortalUsagePage() {
  const { capabilities } = usePlatform();

  return (
    <HostedOnlyRoute areaLabel="Usage statistics">
      <>
        <Title>Usage - Agent Harbor Portal</Title>
        <Show when={capabilities().billing === true} fallback={<CoreUsageView />}>
          <EnhancedUsageContent />
        </Show>
      </>
    </HostedOnlyRoute>
  );
}
