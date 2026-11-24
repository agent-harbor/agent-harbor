/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The server-rendered dashboard's data (moved here from `routes/(app)/index.ssr.tsx`, now `dashboard.ssr.tsx`
 * so the route only wires, specs/WebUI-Testing-Architecture.md, WTA-AREQ9). The
 * route's preload and the page's services read through the same cached
 * functions.
 */

import { cache } from '@solidjs/router';

import { getSessions, getDrafts, getTasks, getUserTeams } from '~/lib/server-data.js';

import { dashboardLogger as logger } from './logger';

// Cache wrapper for SSR data serialization.
// SolidStart requires cache() for createAsync() to properly pre-render data during SSR.
// Without cache(), the data is streamed via <script> tags instead of pre-rendered into HTML,
// causing Playwright tests to time out waiting for DOM elements.
// The (tenantId, projectId) arguments serve as cache keys, ensuring test isolation.
export const getSessionsData = cache(
  async (tenantId?: string, projectId?: string, activeTeam?: string) => {
    'use server';
    logger.log('[Dashboard] Fetching sessions...', { tenantId, projectId, activeTeam });
    const params: Parameters<typeof getSessions>[0] = {
      perPage: 50,
    };
    if (tenantId) params.tenantId = tenantId;
    if (projectId) params.projectId = projectId;
    // Org-Team OT4: fetch the dashboard by the currently-selected team.
    if (activeTeam) params.activeTeam = activeTeam;
    const data = await getSessions(params);
    logger.log(`[Dashboard] Fetched ${data.items.length} sessions`);
    return data;
  },
  'sessions',
);

// The teams/orgs the signed-in user can switch between (Org-Team OT4). Feeds the
// dashboard team switcher.
export const getTeamsData = cache(async () => {
  'use server';
  return getUserTeams();
}, 'user-teams');

// Tasks and drafts are NOT tenant-partitioned in the mock server (unlike
// sessions, which mock_control_store isolates by URL `?org_id=`). If a
// test-supplied org_id is present in the URL, real product data would leak
// across parallel Playwright workers (see webui/e2e-tests investigations —
// tenants like `test-vr-base-*`, `test-toast-visual-*` were seeing task cards
// created by other tests running against the shared default tenant). Return an
// empty listing for isolated test tenants so seeded sessions render instead of
// being masked by unrelated tasks. The (tenantId, projectId) cache keys keep
// results scoped per tenant so parallel workers do not read each other's cache.
export const getTasksData = cache(
  async (tenantId?: string, projectId?: string, activeTeam?: string) => {
    'use server';
    if (tenantId) {
      logger.log('[Dashboard] Skipping tasks fetch for isolated test tenant', {
        tenantId,
        projectId,
      });
      return { tasks: [], total: 0 };
    }
    logger.log('[Dashboard] Fetching tasks...', { activeTeam });
    // Org-Team OT4: fetch the dashboard by the currently-selected team.
    const data = await getTasks(activeTeam ? { limit: 50, activeTeam } : { limit: 50 });
    logger.log(`[Dashboard] Fetched ${data.tasks.length} tasks`);
    return data;
  },
  'tasks',
);

// Drafts ARE tenant-partitioned now: the mock-control surface serves
// `GET /api/v1/drafts` from per-test seeded state when an `?org_id=` scope is
// supplied (see `mock_control::mock_drafts_response`). So pass the scope
// through rather than bailing out on it.
//
// This previously returned [] whenever a tenant was present, because
// `/api/v1/drafts` had no way to scope and would have served the shared
// default tenant. The side effect was that a scoped spec received NO drafts
// and the dashboard fell back to `createFallbackDraft()` — so every dashboard
// draft spec exercised the fallback draft instead of the fixture it had just
// seeded via `__mock__/state`.
//
// NOTE: the sibling `getTasksData` workaround above is deliberately left in
// place. Tasks have no equivalent mock-store path, so returning real tasks for
// a scoped tenant would reintroduce exactly the cross-worker task-card leak
// its comment documents.
export const getDraftsData = cache(async (tenantId?: string, projectId?: string) => {
  'use server';
  logger.log('[Dashboard] Fetching drafts...', { tenantId, projectId });
  const params: Parameters<typeof getDrafts>[0] = {};
  if (tenantId) params.tenantId = tenantId;
  if (projectId) params.projectId = projectId;
  const data = await getDrafts(params);
  logger.log(`[Dashboard] Fetched ${data.length} drafts`);
  return data;
}, 'drafts');

/** The route's preload: fills the cache during SSR so the page renders with its data. */
export async function preloadDashboardData(location: { search: string }): Promise<void> {
  // Skip server function preloading in CSR/client-only mode
  // In CSR builds (like Electron), server functions don't exist
  // The component will fetch data directly via the API client instead
  if (typeof window !== 'undefined' && !import.meta.env.SSR) {
    logger.log('[Route] Skipping server function preload (CSR mode)');
    return;
  }

  // Read org_id and project_id from URL query params for E2E test isolation
  const searchParams = new URLSearchParams(location.search);
  const tenantId = searchParams.get('org_id') || undefined;
  const projectId = searchParams.get('project_id') || undefined;
  // Org-Team OT4: the active team is selected via the `team` query param (the
  // switcher sets it), alongside the `org_id` param.
  const activeTeam = searchParams.get('team') || undefined;

  // SSR mode: Preload dashboard data to ensure it is cached before component renders
  logger.log('[Route] Preloading data...', { tenantId, projectId, activeTeam });
  const [tasks, sessions, drafts] = await Promise.all([
    getTasksData(tenantId, projectId, activeTeam),
    getSessionsData(tenantId, projectId, activeTeam),
    getDraftsData(tenantId, projectId),
    getTeamsData(),
  ]);
  logger.log(
    `[Route] Preloaded ${tasks.tasks.length} tasks, ${sessions.items.length} sessions, ${drafts.length} drafts`,
  );
}
