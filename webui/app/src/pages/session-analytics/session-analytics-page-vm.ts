/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Session Analytics page's ViewModel (Session-Analytics M5, WTA-AREQ4).
 * The page opens at **session** scope (the deep-linked session: the Task
 * Details "N halts prevented" chip's link) and lets the reviewer switch to the
 * containing project, when the session has one, or the installation-wide
 * global tier (specs/Session-Analytics.md, "Analytics Screen").
 */

import { createMemo, createResource, createSignal, type Accessor } from 'solid-js';

import type { AnalyticsQuery, AnalyticsScopeTier } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { AnalyticsScopeOption } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';

import {
  buildAnalyticsView,
  type AnalyticsView,
} from '@agent-harbor/webui-shared/viewmodel/analytics-view-vm';
import type { SessionAnalyticsPageServices } from './services';

export interface SessionAnalyticsPageVM {
  /** The analytics of the selected scope; undefined while it loads. */
  view: Accessor<AnalyticsView | undefined>;
  /** The scope tiers offered: session, project (when known) and global. */
  scopes: Accessor<AnalyticsScopeOption[]>;
  scope: Accessor<AnalyticsScopeTier>;
  selectScope: (tier: AnalyticsScopeTier) => void;
}

export function createSessionAnalyticsPageVM(
  services: SessionAnalyticsPageServices,
  options: { sessionId: Accessor<string> },
): SessionAnalyticsPageVM {
  const { api } = services;
  const [scope, setScope] = createSignal<AnalyticsScopeTier>('session');

  // The containing project, so the Project tier can be scoped.
  const [session] = createResource(options.sessionId, id =>
    id ? api.getSession(id) : Promise.resolve(undefined),
  );
  const projectId = () => session()?.projectId ?? undefined;

  const query = createMemo<AnalyticsQuery>(() => {
    switch (scope()) {
      case 'session':
        return { scope: 'session', id: options.sessionId() };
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
    return api.getAnalytics(q);
  });

  // The prevented-halt leaf names the halts tile labels its rows with; while
  // they are not in, or when they cannot be read, the rows show leaf keys.
  const [leafTable] = createResource(() => api.getPreventedHaltLeaves().catch(() => undefined));

  const view = createMemo<AnalyticsView | undefined>(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r, undefined, leafTable.latest) : undefined;
  });

  const scopes = (): AnalyticsScopeOption[] => {
    const list: AnalyticsScopeOption[] = [
      { tier: 'session', label: format(t({ ctx: 'analytics scope' })`Session`) },
    ];
    if (projectId()) {
      list.push({ tier: 'project', label: format(t({ ctx: 'analytics scope' })`Project`) });
    }
    list.push({ tier: 'global', label: format(t({ ctx: 'analytics scope' })`Global`) });
    return list;
  };

  return { view, scopes, scope, selectScope: setScope };
}
