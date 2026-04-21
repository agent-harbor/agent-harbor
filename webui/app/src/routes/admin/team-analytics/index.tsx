/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin Team Analytics Page
 *
 * Loads the admin-only team analytics snapshot from /admin/team-analytics.
 */

import { Title } from '@solidjs/meta';
import { Show, createMemo, createResource, createSignal } from 'solid-js';
import { isServer } from 'solid-js/web';

import { TeamManagementObservability } from '~/components/admin';
import { teamAnalyticsResponseToSnapshot } from '~/components/admin/team-analytics-api-mapper';
import { adminApiClient } from '~/services/admin/api';
import type { TeamUsagePeriod } from '~/viewmodel/team-management-observability-vm';

export default function AdminTeamAnalyticsPage() {
  const [period, setPeriod] = createSignal<TeamUsagePeriod>('7d');
  const [response] = createResource(period, async selectedPeriod => {
    if (isServer) return undefined;
    return adminApiClient.getTeamAnalytics(selectedPeriod);
  });
  const snapshot = createMemo(() => {
    const data = response();
    return data ? teamAnalyticsResponseToSnapshot(data) : null;
  });

  return (
    <>
      <Title>Team Analytics - Agent Harbor Admin</Title>

      <Show
        when={!response.error}
        fallback={
          <div class="rounded-lg border border-red-500/30 bg-red-900/20 p-4 text-sm text-red-400">
            Failed to load team analytics. Please try again later.
          </div>
        }
      >
        <Show
          when={!response.loading}
          fallback={
            <div class="flex items-center justify-center py-12">
              <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
              <span class="ml-2 text-gray-400">Loading team analytics...</span>
            </div>
          }
        >
          <TeamManagementObservability snapshot={snapshot()} onPeriodChange={setPeriod} />
        </Show>
      </Show>
    </>
  );
}
