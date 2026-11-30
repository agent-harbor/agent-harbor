/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One scheduled task's page (Phase S.8): its configuration and run history,
 * rendered from its page ViewModel. The detail is keyed on its ViewModel, so
 * moving to another task mounts (and loads) that task's detail.
 */

import { Show, type JSX } from 'solid-js';

import { ScheduledTaskDetail } from '@agent-harbor/webui-shared/components/scheduled-tasks/ScheduledTaskDetail';
import type { ScheduledTaskPageVM } from './scheduled-tasks-page-vm';

export function ScheduledTaskPageView(props: { vm: ScheduledTaskPageVM }): JSX.Element {
  return (
    <div class="space-y-6 p-6">
      <Show when={props.vm.detail()} keyed>
        {detail => <ScheduledTaskDetail vm={detail} />}
      </Show>
    </div>
  );
}
