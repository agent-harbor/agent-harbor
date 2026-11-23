/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A fake workspace switcher for the page stories (the task page, the home and
 * conversation pages): three workspaces, switching inside the story, and the
 * New Workspace template picker over the template catalog fixture, and the
 * rows' issue and AREQ counts (specs/Workspace-Index.md) for `agent-harbor`.
 */

import { createSignal } from 'solid-js';
import type { Workspace } from '@agent-harbor/rest-client';

import { templateCatalog } from '~/test/fixtures/org-chart';
import { standInIndexSummary } from './workspace-index';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';

export const STORY_WORKSPACES: Workspace[] = [
  {
    id: 'ws-agent-harbor',
    name: 'agent-harbor',
    slug: 'agent-harbor',
    repoCount: 5,
    createdAt: '2026-01-15T09:00:00Z',
    isDefault: true,
  },
  {
    id: 'ws-client-projects',
    name: 'Client Projects',
    slug: 'client-projects',
    repoCount: 3,
    createdAt: '2026-02-20T14:30:00Z',
    isDefault: false,
  },
  {
    id: 'ws-open-source',
    name: 'Open Source',
    slug: 'open-source',
    repoCount: 8,
    createdAt: '2026-03-05T11:00:00Z',
    isDefault: false,
  },
];

/** The switcher's services over {@link STORY_WORKSPACES}; picking one makes it current. */
export function createFakeWorkspaceSwitcher(): WorkspaceSwitcherServices {
  const [current, setCurrent] = createSignal<Workspace>(STORY_WORKSPACES[0]!);
  return {
    workspaces: () => STORY_WORKSPACES,
    current,
    onSwitch: setCurrent,
    templatePicker: {
      loadTemplates: async () => templateCatalog(),
      onSubmit: async request => ({
        workspaceId: 'ws_01JNEW',
        notice: `Workspace "${request.name}" was created.`,
      }),
    },
    // This repository's own counts (generated); the others have none, as for a
    // workspace whose checkout the server does not host.
    loadIndexSummary: workspace => standInIndexSummary(workspace.id),
  };
}
