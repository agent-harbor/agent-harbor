/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/changes`: the changes sidebar on its own page (RS-AREQ9..RS-AREQ14), for the
 * demo and for reviewing it without a session. `?scope=manager` (default) shows
 * the Manager-conversation scope; `?scope=branch&session=<id>` a branch session's.
 * Pages that embed the sidebar (the task-details page, the Manager
 * conversation page) use `ChangesSidebar` directly.
 */

import { useNavigate, useSearchParams } from '@solidjs/router';
import { Show, type JSX } from 'solid-js';

import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { resolveChangesApi } from '../../components/changes-sidebar/changes-client';

export default function ChangesPage(): JSX.Element {
  const [params] = useSearchParams<{ scope?: string; session?: string; mock?: string }>();
  const navigate = useNavigate();
  const api = () => resolveChangesApi(typeof window !== 'undefined' ? window.location.search : '');
  const scope = () =>
    params.scope === 'branch'
      ? ({ kind: 'branch', sessionId: params.session ?? 'ux-changes' } as const)
      : ({ kind: 'manager' } as const);

  return (
    <div
      class="mx-auto flex h-[calc(100vh-4rem)] max-w-3xl flex-col gap-2 p-3"
      data-testid="changes-page"
    >
      <header class="flex items-center gap-3 text-xs text-secondary">
        <h1 class="text-sm font-semibold text-heading">Changes</h1>
        <a
          class="hover:text-brand"
          href="/changes?scope=manager"
          data-testid="changes-scope-manager"
        >
          Manager conversation
        </a>
        <a
          class="hover:text-brand"
          href="/changes?scope=branch&session=ux-changes"
          data-testid="changes-scope-branch"
        >
          Branch session
        </a>
        <Show when={!params.mock || params.mock === '1'}>
          <span class="ml-auto rounded bg-amber-500/15 px-1.5 py-0.5 text-amber-400">
            mock data
          </span>
        </Show>
      </header>
      <ChangesSidebar
        class="min-h-0 flex-1 rounded border border-bdr"
        api={api()}
        scope={scope()}
        onOpenSession={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
        onOpenConversation={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
      />
    </div>
  );
}
