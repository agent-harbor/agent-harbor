/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/calls` page's live services: the hub's call records
 * (`GET /api/v1/voice/call-records`, `POST /api/v1/manager/urgent-calls/{callId}/mark`)
 * and the browse page's shell, as the notes page wires it.
 */

import { useSearchParams } from '@solidjs/router';
import { createRestSessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';

import {
  createLiveWorkspaceSidebarServices,
  routerUrlQuery,
} from '../../components/sidebar/live-services';
import { usePlatform } from '../../contexts/PlatformContext';
import { apiClient } from '../../lib/api';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import type { CallsPageServices } from './calls-page-vm';

export function createLiveCallsPageServices(
  navigate: CallsPageServices['navigate'],
): CallsPageServices {
  const { capabilities, webSession } = usePlatform();
  const [searchParams, setSearchParams] = useSearchParams();
  return {
    records: {
      list: () => apiClient.listVoiceCallRecords(),
      mark: (id, mark) => apiClient.markUrgentCall(id, mark),
    },
    navigate,
    menuSections: () =>
      getAppMenuSections(capabilities(), { signedInToHub: webSession() !== null }),
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    search: createRestSessionSearchServices(apiClient),
    sidebar: createLiveWorkspaceSidebarServices(
      path => navigate(path),
      routerUrlQuery(
        () => searchParams as Record<string, string | string[] | undefined>,
        (next, options) => setSearchParams(next, options),
      ),
    ),
  };
}
