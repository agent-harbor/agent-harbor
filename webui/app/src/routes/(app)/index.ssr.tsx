/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cache, createAsync, type RouteDefinition, useSearchParams } from '@solidjs/router';
import { Show } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import { TaskFeed } from '../../components/task-feed/TaskFeed';
import { DashboardLoading } from '../../components/dashboard/DashboardLoading';
import { getSessions, getDrafts, getTasks } from '~/lib/server-data.js';

// Simple logger that respects quiet mode for testing
const logger = {
  log: (...args: unknown[]) => {
    const isQuietMode = process.env['QUIET_MODE'] === 'true' || process.env['NODE_ENV'] === 'test';
    if (!isQuietMode) {
      console.log(...args);
    }
  },
};

// Cache wrapper for SSR data serialization.
// SolidStart requires cache() for createAsync() to properly pre-render data during SSR.
// Without cache(), the data is streamed via <script> tags instead of pre-rendered into HTML,
// causing Playwright tests to time out waiting for DOM elements.
// The (tenantId, projectId) arguments serve as cache keys, ensuring test isolation.
const getSessionsData = cache(async (tenantId?: string, projectId?: string) => {
  'use server';
  logger.log('[Dashboard] Fetching sessions...', { tenantId, projectId });
  const params: Parameters<typeof getSessions>[0] = {
    perPage: 50,
  };
  if (tenantId) params.tenantId = tenantId;
  if (projectId) params.projectId = projectId;
  const data = await getSessions(params);
  logger.log(`[Dashboard] Fetched ${data.items.length} sessions`);
  return data;
}, 'sessions');

// Tasks and drafts are NOT tenant-partitioned in the mock server (unlike
// sessions, which mock_control_store isolates by URL `?tenant_id=`). If a
// test-supplied tenant_id is present in the URL, real product data would leak
// across parallel Playwright workers (see webui/e2e-tests investigations —
// tenants like `test-vr-base-*`, `test-toast-visual-*` were seeing task cards
// created by other tests running against the shared default tenant). Return an
// empty listing for isolated test tenants so seeded sessions render instead of
// being masked by unrelated tasks. The (tenantId, projectId) cache keys keep
// results scoped per tenant so parallel workers do not read each other's cache.
const getTasksData = cache(async (tenantId?: string, projectId?: string) => {
  'use server';
  if (tenantId) {
    logger.log('[Dashboard] Skipping tasks fetch for isolated test tenant', {
      tenantId,
      projectId,
    });
    return { tasks: [], total: 0 };
  }
  logger.log('[Dashboard] Fetching tasks...');
  const data = await getTasks({ limit: 50 });
  logger.log(`[Dashboard] Fetched ${data.tasks.length} tasks`);
  return data;
}, 'tasks');

const getDraftsData = cache(async (tenantId?: string, projectId?: string) => {
  'use server';
  if (tenantId) {
    logger.log('[Dashboard] Skipping drafts fetch for isolated test tenant', {
      tenantId,
      projectId,
    });
    return [];
  }
  logger.log('[Dashboard] Fetching drafts...');
  const data = await getDrafts();
  logger.log(`[Dashboard] Fetched ${data.length} drafts`);
  return data;
}, 'drafts');

// Route definition - preload data during SSR
export const route = {
  load: async ({ location }) => {
    // Skip server function preloading in CSR/client-only mode
    // In CSR builds (like Electron), server functions don't exist
    // The component will fetch data directly via the API client instead
    if (typeof window !== 'undefined' && !import.meta.env.SSR) {
      logger.log('[Route] Skipping server function preload (CSR mode)');
      return;
    }

    // Read tenant_id and project_id from URL query params for E2E test isolation
    const searchParams = new URLSearchParams(location.search);
    const tenantId = searchParams.get('tenant_id') || undefined;
    const projectId = searchParams.get('project_id') || undefined;

    // SSR mode: Preload dashboard data to ensure it is cached before component renders
    logger.log('[Route] Preloading data...', { tenantId, projectId });
    const [tasks, sessions, drafts] = await Promise.all([
      getTasksData(tenantId, projectId),
      getSessionsData(tenantId, projectId),
      getDraftsData(tenantId, projectId),
    ]);
    logger.log(
      `[Route] Preloaded ${tasks.tasks.length} tasks, ${sessions.items.length} sessions, ${drafts.length} drafts`,
    );
  },
} satisfies RouteDefinition;

export default function Dashboard() {
  // Read tenant_id and project_id from URL query params
  const [searchParams] = useSearchParams();
  const tenantId = () => {
    const value = searchParams['tenant_id'];
    return Array.isArray(value) ? value[0] : value;
  };
  const projectId = () => {
    const value = searchParams['project_id'];
    return Array.isArray(value) ? value[0] : value;
  };

  // Use cached data - deferStream: false blocks SSR until data is ready
  const tasksData = createAsync(() => getTasksData(tenantId(), projectId()), {
    deferStream: false,
  });
  const sessionsData = createAsync(() => getSessionsData(tenantId(), projectId()), {
    deferStream: false,
  });
  const draftsData = createAsync(() => getDraftsData(tenantId(), projectId()), {
    deferStream: false,
  });

  // DraftProvider is now global (in app.tsx)
  // deferStream: false blocks SSR rendering until async data is ready
  return (
    <>
      <Title>Agent Harbor — Dashboard</Title>
      <Meta
        name="description"
        content="Create and manage AI agent coding sessions with real-time monitoring"
      />
      <Show when={tasksData() && sessionsData() && draftsData()} fallback={<DashboardLoading />}>
        <TaskFeed
          initialTasks={tasksData()!}
          initialSessions={sessionsData()!}
          initialDrafts={draftsData()!}
          onDraftTaskCreated={taskId => {
            console.log(`Task created: ${taskId}`);
            // Could add announcement here if needed
          }}
        />
      </Show>
    </>
  );
}
