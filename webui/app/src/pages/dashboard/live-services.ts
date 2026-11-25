/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The live dashboard services, one set per route
 * (specs/WebUI-Testing-Architecture.md, WTA-AREQ9). The three dashboard routes
 * share the page and differ here: where the data comes from, how a team is
 * chosen and whether the plugin inbox exists. Each factory is called in its
 * route's component body, because the reads are the router's `createAsync`
 * handles and belong to that component's reactive owner.
 *
 * This module, with `ssr-data.ts`, is the only place the dashboard touches the
 * API, the router's data layer and the platform context.
 */

import { createAsync, useSearchParams } from '@solidjs/router';
import { createEffect, onCleanup } from 'solid-js';

import { usePlatform } from '~/contexts/PlatformContext';
import { apiClient } from '~/lib/api.js';
import { createRepositoryCatalog } from '@agent-harbor/webui-shared/state/repository-catalog';

import { dashboardLogger as logger } from './logger';
import { subscribeToSession } from '~/lib/sse-manager.js';
import { getDraftsData, getSessionsData, getTasksData, getTeamsData } from './ssr-data';
import type { DashboardBrowserHandoffs, DashboardServices } from './services';
import { createAuthAwareFetch } from '~/lib/auth-redirect';
import { listOperatorNotifications, respondToNotification } from '~/hooks/useBrowserHandoffs';

type SearchParams = ReturnType<typeof useSearchParams>[0];

/**
 * The browser handoffs over the daemon's Notification Routing routes, with the
 * WebUI's 401-to-sign-in transport (BRW-AREQ2). Same-origin requests carrying
 * the session cookie, which is the person's credential for an answer.
 */
function liveBrowserHandoffs(): DashboardBrowserHandoffs {
  const doFetch = createAuthAwareFetch();
  return { list: listOperatorNotifications(doFetch), respond: respondToNotification(doFetch) };
}

/** A query parameter's first value. */
function firstValue(searchParams: SearchParams, key: string): string | undefined {
  const value = searchParams[key];
  return Array.isArray(value) ? value[0] : value;
}

/**
 * The repository / branch catalog for the draft cards' selectors, scoped like the
 * listings (`GET /repos` and `GET /repositories/:id/branches` are
 * tenant-partitioned, so an unscoped read would serve the default tenant's
 * repositories to a scoped page).
 *
 * Client-only. The branch selector is a client-side TOM Select widget that only
 * exists after hydration, so issuing these two requests during SSR would buy
 * nothing and add latency to every dashboard render. Consumers treat an absent
 * catalog as "no indexed repositories".
 */
function createScopedRepositoryCatalog(searchParams: SearchParams) {
  if (typeof window === 'undefined') return undefined;
  const catalog = createRepositoryCatalog({
    client: apiClient,
    scope: () => {
      const tenantId = firstValue(searchParams, 'org_id');
      const projectId = firstValue(searchParams, 'project_id');
      return {
        ...(tenantId ? { tenantId } : {}),
        ...(projectId ? { projectId } : {}),
      };
    },
  });
  onCleanup(() => catalog.dispose());
  return catalog;
}

/** The sessions read both client variants make. `activeTeam` is for the CSR variant only. */
function sessionParams(
  tenantId: string | undefined,
  projectId: string | undefined,
  activeTeam?: string,
): Parameters<typeof apiClient.listSessions>[0] {
  const params: Parameters<typeof apiClient.listSessions>[0] = { perPage: 50 };
  if (tenantId) params.tenantId = tenantId;
  if (projectId) params.projectId = projectId;
  if (activeTeam) params.activeTeam = activeTeam;
  return params;
}

/** The drafts read both client variants make, scoped like the sessions. */
function draftParams(tenantId: string | undefined, projectId: string | undefined) {
  const params: Parameters<typeof apiClient.listDrafts>[0] = {};
  if (tenantId) params.tenantId = tenantId;
  if (projectId) params.projectId = projectId;
  return params;
}

/** `routes/(app)/dashboard.tsx`: client reads, the plugin inbox, no team switcher. */
export function createDefaultDashboardServices(): DashboardServices {
  const { capabilities, user } = usePlatform();
  const [searchParams] = useSearchParams();
  const tenantId = () => firstValue(searchParams, 'org_id');
  const projectId = () => firstValue(searchParams, 'project_id');

  const tasks = createAsync(async () => {
    // Tasks (and drafts) are NOT tenant-partitioned in the mock server
    // (unlike sessions, which mock_control_store isolates by URL
    // `?org_id=`). If a test-supplied org_id is present in the URL,
    // real product data would leak across parallel Playwright workers —
    // visual-regression/toast-visual specs were seeing task cards created
    // by unrelated tests (e.g. m10/m17 POST /tasks against the shared
    // default tenant), which then masked the seeded session cards via
    // TaskFeed's <Show when=initialTasks.length > 0> branch. Return an
    // empty listing for isolated test tenants so seeded sessions render.
    const currentTenantId = tenantId();
    if (currentTenantId) {
      logger.log('[Dashboard CSR] Skipping tasks fetch for isolated test tenant', {
        tenantId: currentTenantId,
      });
      return { tasks: [], total: 0 };
    }
    logger.log('[Dashboard CSR] Fetching tasks from API...');
    const data = await apiClient.listTasks({ limit: 50 });
    logger.log(`[Dashboard CSR] Fetched ${data.tasks.length} tasks`);
    return {
      tasks: data.tasks,
      total: data.total,
      ...(data.next_page ? { nextPage: data.next_page } : {}),
    };
  });

  const sessions = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching sessions from API...');
    const data = await apiClient.listSessions(sessionParams(tenantId(), projectId()));
    logger.log(`[Dashboard CSR] Fetched ${data.items.length} sessions`);
    return data;
  });

  // Drafts ARE tenant-partitioned now: the mock-control surface serves
  // `GET /api/v1/drafts` from per-test seeded state for a supplied `?org_id=`,
  // and `listDrafts` forwards the scope. So pass it through, as the sessions do.
  const drafts = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching drafts from API...');
    const result = await apiClient.listDrafts(draftParams(tenantId(), projectId()));
    logger.log(`[Dashboard CSR] Fetched ${result.items.length} drafts`);
    return result.items;
  });

  const agents = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching agent capabilities from API...');
    return apiClient.listAgents();
  });

  const repositoryCatalog = createScopedRepositoryCatalog(searchParams);

  return {
    data: { tasks, sessions, drafts, agents },
    events: subscribeToSession,
    diffSession: id => apiClient.diffSession(id),
    createShare: request => apiClient.createAgentHarborFsShare(request),
    browserHandoffs: liveBrowserHandoffs(),
    ...(repositoryCatalog ? { repositoryCatalog } : {}),
    // Gate the EXPERIMENTAL plugin inbox surface on `experimental.plugins`. Off by
    // default in every deployment: with the flag off no plugin inbox runtime is
    // loaded, no `plugin.inbox.state` stream is opened, and no plugin card is
    // rendered, so the default dashboard is unchanged.
    pluginInbox: {
      enabled: () => capabilities().experimentalPlugins === true,
      inboxUrl: () => capabilities().pluginInboxUrl ?? '/api/v1/plugin/inbox',
      eventsUrl: () => capabilities().pluginEventsUrl ?? '/api/v1/plugin/events',
      // The authenticated viewer's tenant, resolved by `/api/v1/user/me` — the exact
      // key the server authorizes the plugin stream against. `orgId` is the same
      // identity and kept as a fallback; absent for single-tenant or
      // unauthenticated viewers, which leaves the default path unchanged.
      tenant: () => user()?.tenantId ?? user()?.orgId,
    },
  };
}

/**
 * `routes/(app)/dashboard.csr.tsx`, which `scripts/build-csr.sh` promotes for the
 * Electron bundle: client reads scoped by the selected team, and a team switcher
 * over the platform's live memberships, with no "All teams" state.
 */
export function createCsrDashboardServices(): DashboardServices {
  const [searchParams, setSearchParams] = useSearchParams();
  const { user, activeTeam, selectTeam } = usePlatform();
  const tenantId = () => firstValue(searchParams, 'org_id');
  const projectId = () => firstValue(searchParams, 'project_id');
  const requestedTeam = () => firstValue(searchParams, 'team');

  // The URL is a navigation/bookmark hint, not authority. Accept it only when
  // it names one of /user/me's live memberships; otherwise replace it with the
  // deterministic context selection. There is intentionally no "All teams"
  // state: every displayed dashboard is bound to one explicit team.
  createEffect(() => {
    const requested = requestedTeam();
    if (requested && requested !== activeTeam() && selectTeam(requested)) return;
    const selected = activeTeam();
    if (selected && requested !== selected) setSearchParams({ team: selected });
  });

  const tasks = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching tasks from API...');
    const params: Parameters<typeof apiClient.listTasks>[0] = { limit: 50 };
    const currentActiveTeam = activeTeam();
    if (currentActiveTeam) params.activeTeam = currentActiveTeam;
    const data = await apiClient.listTasks(params);
    logger.log(`[Dashboard CSR] Fetched ${data.tasks.length} tasks`);
    return {
      tasks: data.tasks,
      total: data.total,
      ...(data.next_page ? { nextPage: data.next_page } : {}),
    };
  });

  const sessions = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching sessions from API...');
    const data = await apiClient.listSessions(sessionParams(tenantId(), projectId(), activeTeam()));
    logger.log(`[Dashboard CSR] Fetched ${data.items.length} sessions`);
    return data;
  });

  const drafts = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching drafts from API...');
    // Scope the read like the sessions: an unscoped list returns the default
    // tenant's drafts rather than the caller's.
    const result = await apiClient.listDrafts(draftParams(tenantId(), projectId()));
    logger.log(`[Dashboard CSR] Fetched ${result.items.length} drafts`);
    return result.items;
  });

  const agents = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching agent capabilities from API...');
    return apiClient.listAgents();
  });

  const repositoryCatalog = createScopedRepositoryCatalog(searchParams);

  return {
    data: { tasks, sessions, drafts, agents },
    events: subscribeToSession,
    diffSession: id => apiClient.diffSession(id),
    createShare: request => apiClient.createAgentHarborFsShare(request),
    browserHandoffs: liveBrowserHandoffs(),
    ...(repositoryCatalog ? { repositoryCatalog } : {}),
    teams: {
      allowAll: false,
      options: () =>
        (user()?.teams ?? []).map(team => ({
          id: team.team_id,
          label: team.label ?? team.name ?? team.team_id,
        })),
      active: () => activeTeam(),
      select: teamId => {
        if (teamId && selectTeam(teamId)) {
          setSearchParams({ team: teamId });
        }
      },
    },
  };
}

/**
 * `routes/(app)/dashboard.ssr.tsx`: server functions whose results are pre-rendered
 * (`deferStream: false` blocks the render until they are ready), the team in the
 * URL, and a switcher that includes "All teams". No agents, no catalog.
 */
export function createSsrDashboardServices(): DashboardServices {
  const [searchParams, setSearchParams] = useSearchParams();
  const tenantId = () => firstValue(searchParams, 'org_id');
  const projectId = () => firstValue(searchParams, 'project_id');
  // Org-Team OT4: the active team selected in the switcher, carried in the URL.
  const activeTeam = () => firstValue(searchParams, 'team');

  // Use cached data - deferStream: false blocks SSR until data is ready
  const tasks = createAsync(() => getTasksData(tenantId(), projectId(), activeTeam()), {
    deferStream: false,
  });
  const sessions = createAsync(() => getSessionsData(tenantId(), projectId(), activeTeam()), {
    deferStream: false,
  });
  const drafts = createAsync(() => getDraftsData(tenantId(), projectId()), {
    deferStream: false,
  });
  const teams = createAsync(() => getTeamsData(), { deferStream: false });

  return {
    data: { tasks, sessions, drafts },
    events: subscribeToSession,
    diffSession: id => apiClient.diffSession(id),
    createShare: request => apiClient.createAgentHarborFsShare(request),
    browserHandoffs: liveBrowserHandoffs(),
    teams: {
      allowAll: true,
      options: () => (teams() ?? []).map(team => ({ id: team.teamId ?? '', label: team.label })),
      active: activeTeam,
      // Switching a team updates the `team` query param, which re-runs the SSR
      // fetches scoped to that team.
      select: teamId => setSearchParams({ team: teamId ?? undefined }),
    },
  };
}
