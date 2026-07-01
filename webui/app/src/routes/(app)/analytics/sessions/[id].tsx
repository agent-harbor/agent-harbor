/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Analytics — the Analytics screen (Session-Analytics M5).
 *
 * This route is the destination of the Task Details header "N halts prevented"
 * chip's deep-link (Session-Analytics M4) and mirrors the TUI
 * `SessionViewerNavIntent::OpenAnalyticsForSession` seam. It renders the full
 * Analytics screen — per-session / per-project / global metric views (prevented
 * halts, agent wait time, CPU/IO ratio, context-size heatmap per role, models,
 * tokens, snapshots + disk footprint, activity, human response) — from the
 * rolled-up records served by `GET /api/v1/analytics`.
 *
 * The view opens at **session** scope (the deep-linked session) and lets the
 * reviewer switch to the containing project or the installation-wide global
 * tier, per `specs/Public/Session-Analytics.md` §"Analytics Screen".
 */

import { createMemo, createResource, createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useParams } from '@solidjs/router';

import type { AnalyticsQuery, AnalyticsScopeTier } from '@agent-harbor/rest-client';
import { apiClient } from '~/lib/api';
import { buildAnalyticsView, type AnalyticsView } from '~/viewmodel/analytics-view-vm';
import {
  AnalyticsScreen,
  type AnalyticsScopeOption,
} from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';

export default function AnalyticsSessionPage() {
  const params = useParams();
  const sessionId = () => params['id'] ?? '';

  // The active scope tier; opens at the deep-linked session.
  const [scope, setScope] = createSignal<AnalyticsScopeTier>('session');

  // Resolve the containing project id so the "Project" tab can be scoped.
  const [session] = createResource(sessionId, id =>
    id ? apiClient.getSession(id) : Promise.resolve(undefined),
  );
  const projectId = () => session()?.projectId ?? undefined;

  const query = createMemo<AnalyticsQuery>(() => {
    switch (scope()) {
      case 'session':
        return { scope: 'session', id: sessionId() };
      case 'project':
        return { scope: 'project', id: projectId() ?? '' };
      case 'global':
        return { scope: 'global' };
    }
  });

  const [rollup] = createResource(query, q => {
    if ((q.scope === 'session' || q.scope === 'project') && !q.id) {
      return Promise.resolve(undefined);
    }
    return apiClient.getAnalytics(q);
  });

  const view = createMemo<AnalyticsView | undefined>(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r) : undefined;
  });

  const scopes = (): AnalyticsScopeOption[] => {
    const list: AnalyticsScopeOption[] = [{ tier: 'session', label: 'Session' }];
    if (projectId()) list.push({ tier: 'project', label: 'Project' });
    list.push({ tier: 'global', label: 'Global' });
    return list;
  };

  return (
    <>
      <Title>Session Analytics</Title>
      <Show
        when={view()}
        fallback={
          <div class="flex h-full items-center justify-center bg-surface-page text-sm text-muted">
            Loading analytics…
          </div>
        }
      >
        <AnalyticsScreen view={view()!} scopes={scopes()} onSelectScope={tier => setScope(tier)} />
      </Show>
    </>
  );
}
