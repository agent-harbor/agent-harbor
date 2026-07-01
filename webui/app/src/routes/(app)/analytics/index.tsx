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
import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';

export default function AnalyticsGlobalPage() {
  const [rollup] = createResource(() => apiClient.getAnalytics({ scope: 'global' }));

  const view = createMemo<AnalyticsView | undefined>(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r) : undefined;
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
        <AnalyticsScreen
          view={view()!}
          scopes={[{ tier: 'global', label: 'Global' }]}
          onSelectScope={() => undefined}
        />
      </Show>
    </>
  );
}
