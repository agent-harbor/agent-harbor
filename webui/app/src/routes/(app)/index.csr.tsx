/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createAsync, type RouteDefinition, useSearchParams } from '@solidjs/router';
import { createEffect, For, Show, onCleanup } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import { createRepositoryCatalog } from '~/state/repository-catalog';
import { TaskFeed } from '../../components/task-feed/TaskFeed';
import { DashboardLoading } from '../../components/dashboard/DashboardLoading';
import { apiClient } from '~/lib/api.js';
import { usePlatform } from '~/contexts/PlatformContext';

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
  const [searchParams, setSearchParams] = useSearchParams();
  const { user, activeTeam, selectTeam } = usePlatform();
  const tenantId = () => {
    const value = searchParams['org_id'];
    return Array.isArray(value) ? value[0] : value;
  };
  const projectId = () => {
    const value = searchParams['project_id'];
    return Array.isArray(value) ? value[0] : value;
  };
  const requestedTeam = () => {
    const value = searchParams['team'];
    return Array.isArray(value) ? value[0] : value;
  };
  const teams = () => user()?.teams ?? [];
  const switchTeam = (teamId: string) => {
    if (selectTeam(teamId)) {
      setSearchParams({ team: teamId });
    }
  };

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

  const tasksData = createAsync(async () => {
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

  // CSR mode: Fetch data directly from API on the client
  const sessionsData = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching sessions from API...');
    const params: Parameters<typeof apiClient.listSessions>[0] = { perPage: 50 };
    const currentTenantId = tenantId();
    const currentProjectId = projectId();
    const currentActiveTeam = activeTeam();
    if (currentTenantId) params.tenantId = currentTenantId;
    if (currentProjectId) params.projectId = currentProjectId;
    if (currentActiveTeam) params.activeTeam = currentActiveTeam;
    const data = await apiClient.listSessions(params);
    logger.log(`[Dashboard CSR] Fetched ${data.items.length} sessions`);
    return data;
  });

  const draftsData = createAsync(async () => {
    logger.log('[Dashboard CSR] Fetching drafts from API...');
    // Scope the read like `sessionsData` above: an unscoped list returns the
    // default tenant's drafts rather than the caller's.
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

  // Repository / branch catalog for the draft cards' TOM Select selectors,
  // scoped exactly like the listings above. Mirrors `index.tsx`; this variant is
  // the one `scripts/build-csr.sh` promotes for the Electron bundle. Guarded on
  // `window` for parity — in a pure CSR bundle it is always defined.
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
      <Show when={teams().length > 0}>
        <nav aria-label="Team switcher" data-testid="team-switcher">
          <For each={teams()}>
            {team => (
              <button
                type="button"
                data-testid="team-option"
                data-team-id={team.team_id}
                aria-pressed={activeTeam() === team.team_id}
                onClick={() => switchTeam(team.team_id)}
              >
                {team.label ?? team.name ?? team.team_id}
              </button>
            )}
          </For>
        </nav>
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
