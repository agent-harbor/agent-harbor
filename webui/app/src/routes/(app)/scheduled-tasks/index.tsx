/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Tasks list page.
 */

import { Title } from '@solidjs/meta';
import { useNavigate } from '@solidjs/router';
import { createMemo } from 'solid-js';
import { ScheduledTasksList } from '@agent-harbor/webui-shared/components/scheduled-tasks/ScheduledTasksList';
import { ScheduledTasksListVM } from '~/viewmodel/scheduled-tasks-list-vm';
import { ScheduledTasksClient } from '~/services/scheduled-tasks-client';
import { API_BASE_URL } from '~/lib/scheduled-tasks-base-url';

export default function ScheduledTasksListPage() {
  const navigate = useNavigate();
  const vm = createMemo(() => {
    const client = new ScheduledTasksClient({ baseUrl: API_BASE_URL });
    return new ScheduledTasksListVM({ client });
  });

  return (
    <>
      <Title>Scheduled Tasks - Agent Harbor</Title>
      <div class="space-y-6 p-6">
        <div>
          <h1 class="text-xl font-semibold text-heading">Scheduled Tasks</h1>
          <p class="mt-1 text-sm text-secondary">
            Operator view of every scheduled task in your tenant. Pause, resume, trigger, or delete
            each row inline; click a name to see the full configuration + run history.
          </p>
        </div>
        <ScheduledTasksList vm={vm()} onOpenDetail={id => navigate(`/scheduled-tasks/${id}`)} />
      </div>
    </>
  );
}
