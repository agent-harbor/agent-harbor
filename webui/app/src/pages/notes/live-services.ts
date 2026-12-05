/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/notes` page's live services (specs/WebUI-PRD.md WNOTES-AREQ1): the
 * hub's notes routes on this origin (`lib/notes/notes-api.ts`), this
 * browser's clock, and the browse page's shell wired as the inbox page and
 * the workspace index wire it (the app menu, the workspace switcher, the top
 * bar's session search and the left sidebar).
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
import { createNotesApi } from '../../lib/notes/notes-api';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import type { NotesPageServices } from './notes-page-vm';

export function createLiveNotesPageServices(
  navigate: NotesPageServices['navigate'],
): NotesPageServices {
  const { capabilities, webSession } = usePlatform();
  // The sidebar's history search is mirrored in `?q=`, as on the task and home pages.
  const [searchParams, setSearchParams] = useSearchParams();
  return {
    api: createNotesApi(),
    now: () => Date.now(),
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
