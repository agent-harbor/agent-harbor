/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Task detail page. The route supplies the
 * page's services and the task id; the page is
 * pages/scheduled-tasks/ScheduledTaskPageView.
 */
import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useParams } from '@solidjs/router';

import { ScheduledTaskPageView } from '~/pages/scheduled-tasks/ScheduledTaskPageView';
import { createScheduledTaskPageVM } from '~/pages/scheduled-tasks/scheduled-tasks-page-vm';
import { useScheduledTasksPageServices } from '~/pages/scheduled-tasks/services-context';

export default function ScheduledTaskDetailPage() {
  const params = useParams<{ id: string }>();
  const vm = createScheduledTaskPageVM(useScheduledTasksPageServices(), {
    taskId: () => params.id,
  });
  return (
    <>
      <Title>{format(t`Scheduled Task - Agent Harbor`)}</Title>
      <ScheduledTaskPageView vm={vm} />
    </>
  );
}
