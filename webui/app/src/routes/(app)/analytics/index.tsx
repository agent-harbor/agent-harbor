/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Analytics screen — global entry (Session-Analytics M5).
 *
 * The destination of the top-bar navigation "Analytics" entry
 * (`specs/Public/WebUI-PRD.md` §top-bar navigation). With no session/project in
 * context the screen opens at the installation-wide **global** tier; the
 * per-session and per-project tiers are reached from a session's deep-link
 * (`/analytics/sessions/:id`).
 */

import { createMemo, createResource, Show } from 'solid-js';
import { Title } from '@solidjs/meta';

import { apiClient } from '~/lib/api';
import { buildAnalyticsView, type AnalyticsView } from '~/viewmodel/analytics-view-vm';
import {
  buildCommercialAnalyticsView,
  type CommercialAnalyticsView,
} from '~/viewmodel/commercial-analytics-view-vm';
import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';
import { CommercialAnalyticsSections } from '@agent-harbor/webui-shared/components/analytics/CommercialAnalyticsSections';
import { usePlatform } from '~/contexts/PlatformContext';

export default function AnalyticsGlobalPage() {
  const { capabilities } = usePlatform();
  // Gate the commercial analytics on the `commercialAnalytics` platform
  // capability. In open-source deployments the flag defaults to false, so the
  // commercial payload is never fetched and its sections are never rendered.
  const commercialEnabled = () => capabilities().commercialAnalytics === true;

  const [rollup] = createResource(() => apiClient.getAnalytics({ scope: 'global' }));

  // Only fetch the commercial payload when the capability is enabled; the source
  // signal is `false` in OSS mode, so `createResource` never runs the fetcher.
  const [platform] = createResource(commercialEnabled, enabled =>
    enabled ? apiClient.getPlatformAnalytics() : Promise.resolve(undefined),
  );

  const view = createMemo<AnalyticsView | undefined>(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r) : undefined;
  });

  const commercialView = createMemo<CommercialAnalyticsView | undefined>(() => {
    if (!commercialEnabled()) return undefined;
    const p = platform();
    return p ? buildCommercialAnalyticsView(p) : undefined;
  });

  return (
    <>
      <Title>Analytics</Title>
      <Show
        when={view()}
        fallback={
          <div class="flex h-full items-center justify-center bg-surface-page text-sm text-muted">
            Loading analytics…
          </div>
        }
      >
        <div class="flex h-full flex-col overflow-auto bg-surface-page">
          <AnalyticsScreen
            view={view()!}
            scopes={[{ tier: 'global', label: 'Global' }]}
            onSelectScope={() => undefined}
          />
          <Show when={commercialEnabled() && commercialView()}>
            <div class="px-6 pb-6">
              <CommercialAnalyticsSections view={commercialView()!} />
            </div>
          </Show>
        </div>
      </Show>
    </>
  );
}
