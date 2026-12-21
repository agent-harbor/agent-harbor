/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's live services: the REST API (never fixture data: a route the
 * server lacks is an error the page shows), the app's session list and agent
 * catalog, and the router's navigation.
 */

import { createRoot, createSignal } from 'solid-js';
import { useSearchParams } from '@solidjs/router';

import { usePlatform } from '../../contexts/PlatformContext';
import { apiClient } from '../../lib/api';
import { createRestComposerAutocomplete } from '../../lib/composer-autocomplete';
import { createRestSessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import {
  createLiveWorkspaceSidebarServices,
  routerUrlQuery,
  sharedHomeApi,
} from '../../components/sidebar/live-services';
import { modelNames } from '../dashboard/dashboard-page-vm';
import { HOME_POLL_MS } from './config';
import { createHomeChangesApi } from './changes-slot';
import type { RestHomeApi } from './rest-api';
import type { HomeFleetServices, HomeLaunchServices, HomeServices } from './services';
import type { SessionEventLike } from '@agent-harbor/webui-shared/lib/fleet-summary/home-capacity';
import type { AgentType, FleetServer, RepositoryItem } from '@agent-harbor/rest-client';
import { ScheduledTasksClient } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';
import { API_BASE_URL } from '../../lib/scheduled-tasks-base-url';
import { POLL_IDLE_MS } from '../../lib/backed-off-poll';

interface Shared {
  api: RestHomeApi;
  models: () => string[];
  autocomplete: ReturnType<typeof createRestComposerAutocomplete>;
  launch: HomeLaunchServices;
}

/**
 * The coding task's launch over the real routes (WHOME-AREQ4, POP-29): the
 * agent catalog (`GET /agents`) and repositories (`GET /repos`), the
 * account picker (`GET /account-picker`), the connected servers (`GET
 * /fleet/servers`), and the create routes (`POST /tasks`, `POST
 * /scheduled-tasks` with its `validate-schedule` preview).
 */
function liveLaunch(agentsRead: Promise<{ items: AgentType[] }>): HomeLaunchServices {
  const [agents, setAgents] = createSignal<AgentType[]>();
  const [repos, setRepos] = createSignal<RepositoryItem[]>([]);
  const [servers, setServers] = createSignal<FleetServer[]>();
  const [serversError, setServersError] = createSignal<string>();
  if (typeof window !== 'undefined') {
    agentsRead.then(
      read => setAgents(read.items ?? []),
      () => setAgents([]),
    );
    apiClient.listRepositories({ perPage: 200 }).then(
      read => setRepos(read.items ?? []),
      () => setRepos([]),
    );
    apiClient.listFleetServers().then(
      read => setServers(read.servers ?? []),
      (error: unknown) => {
        const status = (error as { status?: unknown } | null)?.status;
        // An older server without the route: this machine is the only target.
        if (status !== 404 && status !== 405 && status !== 501) {
          setServersError(error instanceof Error ? error.message : String(error));
        }
        setServers([]);
      },
    );
  }
  const scheduled = new ScheduledTasksClient({ baseUrl: API_BASE_URL });
  return {
    catalog: () => {
      const list = agents();
      if (!list) return undefined;
      return {
        source: {
          agents: list.map(agent => agent.type),
          repositories: repos().map(repo => {
            const url = repo.remoteUrl || repo.url;
            const defaultBranch = repo.defaultBranch || repo.branch;
            return {
              id: repo.id,
              name: repo.displayName || repo.name,
              ...(url ? { url } : {}),
              ...(defaultBranch ? { defaultBranch } : {}),
            };
          }),
          loadAccounts: (agent, repoUrl) =>
            apiClient.getAccountPicker({ agent, ...(repoUrl ? { repo: repoUrl } : {}) }),
        },
        versions: Object.fromEntries(
          list.map(agent => [agent.type, agent.versions[0] ?? 'latest']),
        ),
      };
    },
    fleet: () => {
      const list = servers();
      if (!list) return undefined;
      const error = serversError();
      return {
        servers: list,
        loadExecutors: async server =>
          (await apiClient.listFleetServerExecutors(server)).items ?? [],
        ...(error ? { error } : {}),
      };
    },
    createTask: request => apiClient.createTask(request),
    validateSchedule: (request, signal) => scheduled.validateSchedule(request, signal),
    createScheduledTask: body =>
      scheduled.createScheduledTask(body as unknown as Record<string, unknown>),
  };
}

/**
 * One API and one agent catalog per browser tab: `/home` and `/c/:id` are
 * separate routes that read the same conversations.
 */
let shared: Shared | undefined;

function sharedServices(): Shared {
  if (shared) return shared;
  // The same API the sidebar reads, so a conversation started here is in its tree.
  const api = sharedHomeApi();
  const [models, setModels] = createRoot(() => createSignal<string[]>([]));
  const agentsRead =
    typeof window !== 'undefined' ? apiClient.listAgents() : Promise.resolve({ items: [] });
  agentsRead.then(
    agents => setModels(modelNames(agents)),
    () => setModels([]),
  );
  const launch = createRoot(() => liveLaunch(agentsRead));
  const built = { api, models, launch, autocomplete: createRestComposerAutocomplete(apiClient) };
  // On the server every request would share it; build one per render there.
  if (typeof window !== 'undefined') shared = built;
  return built;
}

/** The deployment's note for the page (a demo's ledger, for one), from the build's environment. */
const DEPLOYMENT_NOTE = (import.meta.env['VITE_HOME_DEMO_NOTE'] as string | undefined)?.trim();

function createLiveHomeFleetServices(): HomeFleetServices {
  return {
    listServers: async () => (await apiClient.listFleetServers()).servers ?? [],
    listAccountLimits: () => apiClient.listAccountLimits(),
    getHomeCapacity: () => apiClient.getHomeCapacity(),
    subscribeAccountLimits: onEvent => {
      if (typeof EventSource === 'undefined') return undefined;
      try {
        const source = apiClient.subscribeAccountLimits(onEvent);
        return { close: () => source.close() };
      } catch {
        return undefined;
      }
    },
    pollMs: POLL_IDLE_MS,
  };
}

export function createLiveHomeServices(
  navigate: (path: string, state?: Record<string, unknown>) => void,
): HomeServices {
  const { api, models, launch, autocomplete } = sharedServices();
  // The same app menu the task page's top bar builds from the platform's capabilities.
  const { capabilities, webSession } = usePlatform();
  // The sidebar's history search is mirrored in `?q=`, as on the task page.
  const [searchParams, setSearchParams] = useSearchParams();
  const changes = createHomeChangesApi({
    read: async (sessionId, path) => (await apiClient.readSessionFile(sessionId, path)).blob.text(),
  });
  return {
    api,
    navigate,
    sidebar: createLiveWorkspaceSidebarServices(
      path => navigate(path),
      routerUrlQuery(
        () => searchParams as Record<string, string | string[] | undefined>,
        (next, options) => setSearchParams(next, options),
      ),
    ),
    pollMs: HOME_POLL_MS,
    models,
    // The composer's completion over the REST routes (WAC-AREQ6).
    autocomplete,
    launch,
    changes,
    fleet: createLiveHomeFleetServices(),
    // Sign out too when the browser is signed in to a hub (WSIGN-AREQ3), as the Navbar's menu.
    menuSections: () =>
      getAppMenuSections(capabilities(), { signedInToHub: webSession() !== null }),
    // The workspace switcher, wired as the app's navbar wires it.
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    // The top bar search box's session search and values (HSS4), as the shell bar's.
    search: createRestSessionSearchServices(apiClient),
    subscribeSessionEvents: (sessionId, onEvent) => {
      if (typeof EventSource === 'undefined') return undefined;
      try {
        const source = apiClient.subscribeToSessionEvents(sessionId, event => {
          onEvent(event as unknown as SessionEventLike);
        });
        return { close: () => source.close() };
      } catch {
        return undefined;
      }
    },
    getSessionResourceMetrics: sessionId => apiClient.getSessionResourceMetrics(sessionId),
    ...(DEPLOYMENT_NOTE ? { notice: DEPLOYMENT_NOTE } : {}),
  };
}
