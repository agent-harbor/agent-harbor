/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Details Page route. The page itself is `TaskDetailsPageView` driven by
 * `createTaskDetailsPageVM` (specs/WebUI-Testing-Architecture.md, WTA-AREQ3,
 * WTA-AREQ4 and WTA-AREQ8); this module only obtains the page's services (the
 * live ones, unless a provider supplies others) and the inbox's answers, and
 * hands them to the ViewModel that keeps the item pages mounted (TDP-AREQ1), so
 * Storybook renders the very same page over fake services.
 */

import { useSearchParams } from '@solidjs/router';

import { useInbox } from '../../../contexts/InboxContext';
import { useTaskDetailsServices } from '../../../pages/task-details/services-context';
import { createTaskDetailsPagesVM } from '../../../pages/task-details/task-details-pages-vm';
import { taskPagePanel } from '../../../pages/task-details/task-page-panel';
import { TaskDetailsWarmPageView } from '../../../pages/task-details/TaskDetailsWarmPageView';

export default function TaskDetailsPage() {
  const services = useTaskDetailsServices();
  const inbox = useInbox();
  const [search] = useSearchParams();
  // Built once per mounted route, not in the JSX prop: the view reads its props lazily.
  const vm = createTaskDetailsPagesVM(
    services,
    {
      next: () => inbox?.nextSessionId() ?? null,
      prev: () => inbox?.prevSessionId() ?? null,
      opening: () => inbox?.openingSessionId() ?? null,
    },
    taskPagePanel(search),
  );
  return <TaskDetailsWarmPageView vm={vm} />;
}
