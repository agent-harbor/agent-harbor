/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index page's live services: the REST client's workspace index
 * calls (specs/Workspace-Index.md § REST API), the app menu and the workspace
 * switcher as the other pages wire them.
 */

import { useSearchParams } from '@solidjs/router';

import { usePlatform } from '../../contexts/PlatformContext';
import {
  createLiveWorkspaceSidebarServices,
  routerUrlQuery,
} from '../../components/sidebar/live-services';
import { apiClient } from '../../lib/api';
import { createRestSessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import type { WorkspaceIndexServices } from './services';

export function createLiveWorkspaceIndexServices(
  navigate: WorkspaceIndexServices['navigate'],
): WorkspaceIndexServices {
  const { capabilities, webSession } = usePlatform();
  // The sidebar's history search is mirrored in `?q=`, as on the task and home pages.
  const [searchParams, setSearchParams] = useSearchParams();
  return {
    api: {
      listIssues: id => apiClient.listWorkspaceIssues(id),
      getIssue: (id, name) => apiClient.getWorkspaceIssue(id, name),
      listAreqs: id => apiClient.listWorkspaceAreqs(id),
      getAreq: (id, areqId) => apiClient.getWorkspaceAreq(id, areqId),
    },
    navigate,
    menuSections: () =>
      getAppMenuSections(capabilities(), { signedInToHub: webSession() !== null }),
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    // The top bar search box's session search and values (HSS4), as the shell bar's.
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
