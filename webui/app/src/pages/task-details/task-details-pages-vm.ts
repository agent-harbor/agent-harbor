/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details pages kept mounted at once (specs/WebUI-Task-Details-Page.md,
 * TDP-AREQ1: Next is a visibility swap). The page of the item on screen and the
 * pages of the items Next and Prev open are all built; only the one on screen
 * is visible. Choosing Next changes the route id, which changes which entry is
 * shown, with no request and no page built on the way.
 */

import type { Accessor } from 'solid-js';

import { createWarmItemCache } from '../../viewmodel/warm-item-cache-vm';
import type { TaskDetailsServices } from './services';
import {
  createTaskDetailsPageVM,
  createTaskDetailsViewerState,
  type TaskDetailsPageVM,
} from './task-details-page-vm';

/** The inbox selector's answers, as accessors (the cache never decides order). */
export interface WarmNeighbours {
  next: Accessor<string | null>;
  prev: Accessor<string | null>;
  /** The item Prev / Next is opening and the route has not reached yet. */
  opening: Accessor<string | null>;
}

/**
 * The services of the page kept for `id`. Its route id is fixed, so the page
 * stays on its item while the route moves to another one. Only the page on
 * screen reads or writes the URL's query.
 */
function servicesForItem(
  services: TaskDetailsServices,
  id: string,
  shown: () => boolean,
): TaskDetailsServices {
  return {
    ...services,
    router: {
      ...services.router,
      routeId: () => id,
      searchParams: () => (shown() ? services.router.searchParams() : {}),
      setSearchParams: (params, options) => {
        if (shown()) services.router.setSearchParams(params, options);
      },
    },
  };
}

import type { TaskPagePanel } from './task-page-panel';

export function createTaskDetailsPagesVM(
  services: TaskDetailsServices,
  neighbours: WarmNeighbours,
  // The popup the page's `?panel=` names: it opens with the page shown, not with
  // the neighbours kept mounted off-screen.
  panel?: TaskPagePanel,
) {
  const cache = createWarmItemCache({
    shown: services.router.routeId,
    next: neighbours.next,
    prev: neighbours.prev,
    opening: neighbours.opening,
  });
  // One set of viewer choices for every page kept mounted, so the next page opens the way this one is.
  const viewer = createTaskDetailsViewerState(services);
  return {
    /** The ids to keep mounted, in a stable order. */
    entries: cache.entries,
    isShown: cache.isShown,
    /**
     * The page ViewModel of one entry. Call it once per entry, inside the
     * entry's own reactive owner, so the page is disposed with the entry.
     */
    pageFor(id: string): TaskDetailsPageVM {
      return createTaskDetailsPageVM(
        servicesForItem(services, id, () => cache.isShown(id)),
        {
          active: () => cache.isShown(id),
          viewer,
          ...(panel && cache.isShown(id) ? { usagePopup: panel } : {}),
        },
      );
    },
  };
}

export type TaskDetailsPagesVM = ReturnType<typeof createTaskDetailsPagesVM>;
