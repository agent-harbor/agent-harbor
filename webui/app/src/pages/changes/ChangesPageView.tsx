/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/changes`: the changes sidebar on its own page, for the demo and for
 * reviewing it without a session, with links to its two scopes.
 */

import type { JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import type { ChangesPageVM } from './changes-page-vm';

export function ChangesPageView(props: { vm: ChangesPageVM }): JSX.Element {
  return (
    <div
      class="mx-auto flex h-[calc(100vh-4rem)] max-w-3xl flex-col gap-2 p-3"
      data-testid="changes-page"
    >
      <header class="flex items-center gap-3 text-xs text-secondary">
        <h1 class="text-sm font-semibold text-heading">{format(t({ ctx: 'noun' })`Changes`)}</h1>
        <a
          class="hover:text-brand"
          href="/changes?scope=manager"
          data-testid="changes-scope-manager"
        >
          {format(t`Manager conversation`)}
        </a>
        <a
          class="hover:text-brand"
          href="/changes?scope=branch&session=ux-changes"
          data-testid="changes-scope-branch"
        >
          {format(t`Branch session`)}
        </a>
      </header>
      <ChangesSidebar
        class="min-h-0 flex-1 rounded border border-bdr"
        api={props.vm.api}
        scope={props.vm.scope()}
        onOpenSession={props.vm.openSession}
      />
    </div>
  );
}
