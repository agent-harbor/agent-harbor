/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Task detail page.
 */

import { Title } from '@solidjs/meta';
import { useParams } from '@solidjs/router';
import { createMemo } from 'solid-js';
import { ScheduledTaskDetail } from '@agent-harbor/webui-shared/components/scheduled-tasks/ScheduledTaskDetail';
import { ScheduledTaskDetailVM } from '~/viewmodel/scheduled-task-detail-vm';
import { ScheduledTasksClient } from '~/services/scheduled-tasks-client';
import { API_BASE_URL } from '~/lib/scheduled-tasks-base-url';

export default function ScheduledTaskDetailPage() {
  const params = useParams<{ id: string }>();

  const vm = createMemo(() => {
    const client = new ScheduledTasksClient({ baseUrl: API_BASE_URL });
    return new ScheduledTaskDetailVM({ client, taskId: params.id });
  });

  return (
    <>
      <Title>Scheduled Task - Agent Harbor</Title>
      <div class="space-y-6 p-6">
        <ScheduledTaskDetail vm={vm()} />
      </div>
    </>
  );
}
