/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page's live services: `GET /api/v1/inbox` in the page's scope,
 * the app's inbox for opening an item and approving a budget pause (so the
 * bell, Next and Prev follow), the task page's changes reads, and the browse
 * page's shell as the workspace index wires it.
 */

import { useSearchParams } from '@solidjs/router';

import {
  createLiveWorkspaceSidebarServices,
  routerUrlQuery,
} from '../../components/sidebar/live-services';
import { inboxItemPath, useInbox } from '../../contexts/InboxContext';
import { usePlatform } from '../../contexts/PlatformContext';
import { apiClient } from '../../lib/api';
import { requestScopeQuery } from '../../lib/inbox-page-path';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { currentRequestScope } from '../../state/live-store';
import { createLiveTaskChangesApi } from '../task-details/live-services';
import type { InboxPageServices } from './services';

export function createLiveInboxPageServices(
  navigate: InboxPageServices['navigate'],
): InboxPageServices {
  const { capabilities, webSession } = usePlatform();
  const inbox = useInbox();
  // The sidebar's history search is mirrored in `?q=`, as on the task and home pages.
  const [searchParams, setSearchParams] = useSearchParams();
  return {
    readInbox: () => apiClient.getInbox(currentRequestScope()),
    openItem: item => (inbox ? inbox.open(item) : navigate(inboxItemPath(item))),
    ...(inbox ? { approveBudget: inbox.approveBudget } : {}),
    changes: createLiveTaskChangesApi(),
    scopeQuery: requestScopeQuery,
    navigate,
    menuSections: () =>
      getAppMenuSections(capabilities(), { signedInToHub: webSession() !== null }),
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    sidebar: createLiveWorkspaceSidebarServices(
      path => navigate(path),
      routerUrlQuery(
        () => searchParams as Record<string, string | string[] | undefined>,
        (next, options) => setSearchParams(next, options),
      ),
    ),
  };
}
