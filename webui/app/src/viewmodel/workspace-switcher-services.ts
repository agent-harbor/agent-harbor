/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the workspace switcher at the head of a page's breadcrumb reaches
 * (the task page, the home and conversation pages): the workspaces it lists,
 * the current one, and the New Workspace template picker. The live route
 * builds them as the old global navbar did (`lib/workspace-switcher-live.ts`);
 * a story or a test supplies a fake.
 *
 * Types and pure helpers only (no SolidJS, no API client).
 */

import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';

import type { LoadTemplates, SubmitWorkspaceTemplate } from './workspace-template-picker-vm';

export interface WorkspaceSwitcherServices {
  /** The workspaces offered; absent: the default workspace alone. */
  workspaces?: () => Workspace[];
  /** The current workspace; absent: the list's default one. */
  current?: () => Workspace | undefined;
  /** The operator picked another workspace. */
  onSwitch?: (workspace: Workspace) => void;
  /** "Create Workspace" opens the template picker (Workspace-Templates M6). */
  templatePicker?: {
    loadTemplates: LoadTemplates;
    onSubmit: SubmitWorkspaceTemplate;
  };
  /**
   * A workspace's issue and AREQ counts for its row (specs/Workspace-Index.md,
   * WSIX-AREQ1); absent: the rows show no counters.
   */
  loadIndexSummary?: (workspace: Workspace) => Promise<WorkspaceIndexSummary | null>;
  /**
   * Reads one workspace by id (`GET /api/v1/workspaces/{id}`), for a page
   * about a workspace the switcher does not list (WSIX-AREQ8); a rejection or
   * `null`: the page names it by its id.
   */
  loadWorkspace?: (id: string) => Promise<Pick<Workspace, 'id' | 'name'> | null>;
}

/** The workspace shown when no workspace data is loaded (the old navbar's default). */
export const DEFAULT_WORKSPACE: Workspace = {
  id: 'default',
  name: 'Agent Harbor',
  slug: 'agent-harbor',
  repoCount: 0,
  createdAt: '',
  isDefault: true,
};

/**
 * The list and the current workspace the switcher shows. `fallbackName` names
 * the default workspace when nothing else does (the task's workspace, as the
 * task page's breadcrumb used to show it).
 */
export function resolveWorkspaces(
  services: WorkspaceSwitcherServices | undefined,
  fallbackName?: string,
): { workspaces: Workspace[]; current: Workspace } {
  const listed = services?.workspaces?.() ?? [];
  const fallback = fallbackName ? { ...DEFAULT_WORKSPACE, name: fallbackName } : DEFAULT_WORKSPACE;
  const current =
    services?.current?.() ??
    (fallbackName ? listed.find(w => w.name === fallbackName) : undefined) ??
    listed.find(w => w.isDefault) ??
    listed[0] ??
    fallback;
  const workspaces = listed.some(w => w.id === current.id) ? listed : [current, ...listed];
  return { workspaces, current };
}

/**
 * The workspace a page is about (a workspace's index pages,
 * `/workspaces/:id/issues|areqs`), which its breadcrumb item names whether or
 * not it is the selected one (specs/Workspace-Index.md, WSIX-AREQ8;
 * workspace-index.md WSI-47): the switcher's entry for it, else the one read
 * by id (`found`, from `loadWorkspace`), else one named by its id (a workspace
 * the operator cannot read, or while the read is pending).
 */
export function pageWorkspace(
  listed: readonly Workspace[],
  workspaceId: string,
  found?: Pick<Workspace, 'id' | 'name'> | null,
): Workspace {
  const named = found && found.id === workspaceId ? found.name : workspaceId;
  return (
    listed.find(w => w.id === workspaceId) ?? {
      ...DEFAULT_WORKSPACE,
      id: workspaceId,
      name: named,
      slug: workspaceId,
      isDefault: false,
    }
  );
}
