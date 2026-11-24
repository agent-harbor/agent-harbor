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
import type { HomeServices } from './services';

interface Shared {
  api: RestHomeApi;
  models: () => string[];
  autocomplete: ReturnType<typeof createRestComposerAutocomplete>;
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
  if (typeof window !== 'undefined') {
    apiClient.listAgents().then(
      agents => setModels(modelNames(agents)),
      () => setModels([]),
    );
  }
  const built = { api, models, autocomplete: createRestComposerAutocomplete(apiClient) };
  // On the server every request would share it; build one per render there.
  if (typeof window !== 'undefined') shared = built;
  return built;
}

/** The deployment's note for the page (a demo's ledger, for one), from the build's environment. */
const DEPLOYMENT_NOTE = (import.meta.env['VITE_HOME_DEMO_NOTE'] as string | undefined)?.trim();

export function createLiveHomeServices(
  navigate: (path: string, state?: Record<string, unknown>) => void,
): HomeServices {
  const { api, models, autocomplete } = sharedServices();
  // The same app menu the task page's top bar builds from the platform's capabilities.
  const { capabilities, webSession } = usePlatform();
  // The sidebar's history search is mirrored in `?q=`, as on the task page.
  const [searchParams, setSearchParams] = useSearchParams();
  const changes = createHomeChangesApi({
    read: async (sessionId, path) => (await apiClient.readSessionFile(sessionId, path)).blob.text(),
  });
  return {
    api,
    // Production shows no fixture data (rest-api.ts): nothing is mocked.
    mocked: () => [],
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
    changes,
    // Sign out too when the browser is signed in to a hub (WSIGN-AREQ3), as the Navbar's menu.
    menuSections: () =>
      getAppMenuSections(capabilities(), { signedInToHub: webSession() !== null }),
    // The workspace switcher, wired as the app's navbar wires it.
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    ...(DEPLOYMENT_NOTE ? { notice: DEPLOYMENT_NOTE } : {}),
  };
}
