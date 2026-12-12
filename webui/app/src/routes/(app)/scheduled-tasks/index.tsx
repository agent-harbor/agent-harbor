/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Tasks list page. The route supplies the
 * page's services and the navigation adapter; the page is
 * pages/scheduled-tasks/ScheduledTasksPageView.
 */
import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useNavigate } from '@solidjs/router';

import { ScheduledTasksPageView } from '~/pages/scheduled-tasks/ScheduledTasksPageView';
import { createScheduledTasksPageVM } from '~/pages/scheduled-tasks/scheduled-tasks-page-vm';
import { useScheduledTasksPageServices } from '~/pages/scheduled-tasks/services-context';

export default function ScheduledTasksListPage() {
  const navigate = useNavigate();
  const vm = createScheduledTasksPageVM(useScheduledTasksPageServices(), {
    openDetail: id => navigate(`/scheduled-tasks/${id}`),
  });
  return (
    <>
      <Title>{format(t`Scheduled Tasks - Agent Harbor`)}</Title>
      <ScheduledTasksPageView vm={vm} />
    </>
  );
}
