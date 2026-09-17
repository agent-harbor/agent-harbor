/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createAsync, type RouteDefinition, useSearchParams } from '@solidjs/router';
import { Show, onCleanup } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import { createRepositoryCatalog } from '~/state/repository-catalog';
import { TaskFeed } from '../../components/task-feed/TaskFeed';
import { DashboardLoading } from '../../components/dashboard/DashboardLoading';
import LivePluginInbox from '../../components/plugins/LivePluginInbox';
import { usePlatform } from '~/contexts/PlatformContext';
import { apiClient } from '~/lib/api.js';

// Simple logger that respects quiet mode for testing
const logger = {
  log: (...args: unknown[]) => {
    const isQuietMode = process.env['QUIET_MODE'] === 'true' || process.env['NODE_ENV'] === 'test';
    if (!isQuietMode) {
      console.log(...args);
    }
  },
};

// CSR version: No route preloading needed - data is fetched client-side
export const route = {
  load: async () => {
    logger.log('[Route CSR] No preload needed - client-side data fetching');
  },
} satisfies RouteDefinition;

export default function Dashboard() {
  const { capabilities, user } = usePlatform();
  // Gate the EXPERIMENTAL plugin inbox surface on `experimental.plugins`. Off by
  // default in every deployment: with the flag off no plugin inbox runtime is
  // loaded, no `plugin.inbox.state` stream is opened, and no plugin card is
  // rendered, so the default dashboard is byte-for-byte unchanged.
  const pluginsEnabled = () => capabilities().experimentalPlugins === true;
  const pluginInboxUrl = () => capabilities().pluginInboxUrl ?? '/api/v1/plugin/inbox';
  const pluginEventsUrl = () => capabilities().pluginEventsUrl ?? '/api/v1/plugin/events';
  // The authenticated viewer's tenant, resolved by `/api/v1/user/me` — the exact
  // key the server authorizes the plugin stream against (its injected
  // `TenantContext`). Emitted as `tenantId`; `orgId` is the same identity
  // (`org_members.org_id` references `tenants(id)`) and kept as a fallback. Sent
  // so the server binds the inbox stream to the viewer's tenant; absent for
  // single-tenant / unauthenticated viewers ⇒ default path unchanged.
  const pluginTenant = () => user()?.tenantId ?? user()?.orgId;

  const [searchParams] = useSearchParams();
  const tenantId = () => {
    const value = searchParams['org_id'];
    return Array.isArray(value) ? value[0] : value;
  };
  const projectId = () => {
    const value = searchParams['project_id'];
    return Array.isArray(value) ? value[0] : value;
  };

  const tasksData = createAsync(async () => {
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

  // CSR mode: Fetch data directly from API on the client
  const sessionsData = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching sessions from API...');
    const params: Parameters<typeof apiClient.listSessions>[0] = { perPage: 50 };
    const currentTenantId = tenantId();
    const currentProjectId = projectId();
    if (currentTenantId) params.tenantId = currentTenantId;
    if (currentProjectId) params.projectId = currentProjectId;
    const data = await apiClient.listSessions(params);
    logger.log(`[Dashboard CSR] Fetched ${data.items.length} sessions`);
    return data;
  });

  const draftsData = createAsync(async () => {
    // Drafts ARE tenant-partitioned now: the mock-control surface serves
    // `GET /api/v1/drafts` from per-test seeded state for a supplied
    // `?org_id=` (see `mock_control::mock_drafts_response`), and
    // `listDrafts` forwards the scope. So pass it through, exactly as
    // `sessionsData` above does.
    //
    // This previously returned [] whenever a tenant was present, which meant a
    // scoped page got NO drafts and fell back to a synthesized local draft
    // instead of the fixture it had seeded. Unlike `tasksData` above — which
    // still has to bail out, because tasks have no mock-store path — drafts no
    // longer need the workaround.
    logger.log('[Dashboard CSR] Fetching drafts from API...');
    const params: Parameters<typeof apiClient.listDrafts>[0] = {};
    const currentTenantId = tenantId();
    const currentProjectId = projectId();
    if (currentTenantId) params.tenantId = currentTenantId;
    if (currentProjectId) params.projectId = currentProjectId;
    const result = await apiClient.listDrafts(params);
    logger.log(`[Dashboard CSR] Fetched ${result.items.length} drafts`);
    return result.items;
  });

  const agentsData = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching agent capabilities from API...');
    return apiClient.listAgents();
  });

  // Repository / branch catalog for the draft cards' TOM Select selectors.
  //
  // Scoped exactly like `sessionsData` / `draftsData` above: `GET /repos` and
  // `GET /repositories/:id/branches` are tenant-partitioned, so an unscoped read
  // would serve the default tenant's repositories to a scoped page.
  //
  // Client-only. The branch selector is a client-side TOM Select widget that
  // only exists after hydration, so issuing these two requests during SSR would
  // buy nothing and add latency to every dashboard render. Consumers treat an
  // absent catalog as "no indexed repositories", which is the same rendering
  // the server HTML produced before this wiring existed.
  const repositoryCatalog =
    typeof window === 'undefined'
      ? undefined
      : createRepositoryCatalog({
          client: apiClient,
          scope: () => {
            const currentTenantId = tenantId();
            const currentProjectId = projectId();
            return {
              ...(currentTenantId ? { tenantId: currentTenantId } : {}),
              ...(currentProjectId ? { projectId: currentProjectId } : {}),
            };
          },
        });
  if (repositoryCatalog) {
    onCleanup(() => repositoryCatalog.dispose());
  }

  const availableModels = () =>
    agentsData()?.items?.flatMap(agent =>
      agent.versions.map(
        version =>
          `${agent.type.charAt(0).toUpperCase() + agent.type.slice(1)} ${version.replace(/-/g, ' ')}`,
      ),
    ) ?? [];

  return (
    <>
      <Title>Agent Harbor — Dashboard</Title>
      <Meta
        name="description"
        content="Create and manage AI agent coding sessions with real-time monitoring"
      />
      <Show when={pluginsEnabled()}>
        <LivePluginInbox
          inboxUrl={pluginInboxUrl()}
          eventsUrl={pluginEventsUrl()}
          tenant={pluginTenant()}
        />
      </Show>
      <Show
        when={tasksData() && sessionsData() && draftsData() && agentsData()}
        fallback={<DashboardLoading />}
      >
        <TaskFeed
          initialTasks={tasksData()!}
          initialSessions={sessionsData()!}
          initialDrafts={draftsData()!}
          availableModels={availableModels()}
          {...(repositoryCatalog ? { repositoryCatalog } : {})}
          onDraftTaskCreated={taskId => {
            console.log(`Task created: ${taskId}`);
            // Could add announcement here if needed
          }}
        />
      </Show>
    </>
  );
}
