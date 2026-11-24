/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/workspaces/:id/issues` and `/workspaces/:id/areqs`: the workspace index's
 * browse page (specs/Workspace-Index.md, WSIX-AREQ4), where the workspace
 * selector's counters lead (WSIX-AREQ3). `?item=` selects an issue or an AREQ.
 * Any other tab name goes to the issues tab.
 */

import { Navigate, useParams, useSearchParams } from '@solidjs/router';
import { Show } from 'solid-js';

import { WorkspaceIndexPageView } from '../../../../pages/workspace-index/WorkspaceIndexPageView';
import { createWorkspaceIndexPageVM } from '../../../../pages/workspace-index/workspace-index-page-vm';
import { useWorkspaceIndexServices } from '../../../../pages/workspace-index/services-context';
import { isWorkspaceIndexTab, workspaceIndexHref } from '../../../../viewmodel/workspace-index-vm';

export default function WorkspaceIndexRoute() {
  const params = useParams<{ id: string; tab: string }>();
  const [search] = useSearchParams<{ item?: string }>();
  const vm = createWorkspaceIndexPageVM(useWorkspaceIndexServices(), {
    workspaceId: () => params.id,
    tab: () => (isWorkspaceIndexTab(params.tab) ? params.tab : 'issues'),
    item: () => (typeof search.item === 'string' && search.item !== '' ? search.item : undefined),
  });
  return (
    <Show
      when={isWorkspaceIndexTab(params.tab)}
      fallback={<Navigate href={workspaceIndexHref(params.id, 'issues')} />}
    >
      <WorkspaceIndexPageView vm={vm} />
    </Show>
  );
}
