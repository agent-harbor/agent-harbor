/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Scheduled Tasks list page (Phase S.8): the operator's view of every
 * scheduled task in the tenant, rendered from its page ViewModel.
 */

import type { JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { ScheduledTasksList } from '@agent-harbor/webui-shared/components/scheduled-tasks/ScheduledTasksList';
import type { ScheduledTasksPageVM } from './scheduled-tasks-page-vm';

export function ScheduledTasksPageView(props: { vm: ScheduledTasksPageVM }): JSX.Element {
  return (
    <div class="space-y-6 p-6">
      <div>
        <h1 class="text-xl font-semibold text-heading">{format(t`Scheduled Tasks`)}</h1>
        <p class="mt-1 text-sm text-secondary">
          {format(
            t`Operator view of every scheduled task in your tenant. Pause, resume, trigger, or delete each row inline; click a name to see the full configuration + run history.`,
          )}
        </p>
      </div>
      <ScheduledTasksList vm={props.vm.list} onOpenDetail={id => props.vm.openDetail(id)} />
    </div>
  );
}
