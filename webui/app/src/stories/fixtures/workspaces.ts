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
import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';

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

/** A workspace with a long name: the crumb's truncation (TOP-61). */
export const LONG_NAME_WORKSPACE: Workspace = {
  id: 'ws-long-name',
  name: 'payments-platform-reconciliation-monorepo',
  slug: 'payments-platform-reconciliation-monorepo',
  repoCount: 14,
  createdAt: '2026-04-01T08:00:00Z',
  isDefault: false,
};

/** A known index with nothing live and nothing outstanding (WSIX-AREQ2: `0`, shown). */
export const EMPTY_INDEX_SUMMARY: WorkspaceIndexSummary = {
  workspaceId: 'ws-agent-harbor',
  revision: 'r-empty',
  computedAt: '2026-11-24T09:00:00Z',
  issues: {
    total: 3,
    live: 0,
    byStatus: { filed: 0, provisional: 0, open: 0, in_progress: 0, nonconforming: 3 },
    legacyMarkdown: 0,
  },
  areqs: {
    total: 12,
    outstanding: 0,
    byStatus: {
      proposed: 0,
      approved: 0,
      planned: 0,
      implemented: 12,
      rejected: 0,
      superseded: 0,
      withdrawn: 0,
    },
    uncarded: 0,
  },
};

export interface FakeWorkspaceSwitcherOptions {
  /** The workspaces listed; default {@link STORY_WORKSPACES}. */
  workspaces?: Workspace[];
  /** The current one; default the first listed. */
  current?: Workspace;
  /** The counts; default this repository's own for `ws-agent-harbor`, none for the others. */
  loadIndexSummary?: WorkspaceSwitcherServices['loadIndexSummary'];
}

/** Counts that never arrive: the skeletons (WSIX-AREQ2). */
export const pendingIndexSummary: NonNullable<WorkspaceSwitcherServices['loadIndexSummary']> = () =>
  new Promise(() => undefined);

/** The switcher's services over {@link STORY_WORKSPACES}; picking one makes it current. */
export function createFakeWorkspaceSwitcher(
  options: FakeWorkspaceSwitcherOptions = {},
): WorkspaceSwitcherServices {
  const listed = options.workspaces ?? STORY_WORKSPACES;
  const [current, setCurrent] = createSignal<Workspace>(options.current ?? listed[0]!);
  return {
    workspaces: () => listed,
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
    loadIndexSummary: options.loadIndexSummary ?? (workspace => standInIndexSummary(workspace.id)),
  };
}
