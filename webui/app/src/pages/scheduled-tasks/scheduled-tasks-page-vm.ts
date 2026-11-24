/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Scheduled Tasks pages' ViewModels (WTA-AREQ4). The list page owns a
 * list ViewModel and opens a task through the route's navigation adapter; the
 * task page owns one detail ViewModel per task id, so following a link to
 * another task loads that task.
 */

import { createMemo, type Accessor } from 'solid-js';

import { ScheduledTasksListVM } from '@agent-harbor/webui-shared/viewmodel/scheduled-tasks-list-vm';
import { ScheduledTaskDetailVM } from '@agent-harbor/webui-shared/viewmodel/scheduled-task-detail-vm';
import type { ScheduledTasksPageServices } from './services';

export interface ScheduledTasksPageVM {
  list: ScheduledTasksListVM;
  openDetail: (id: string) => void;
}

export function createScheduledTasksPageVM(
  services: ScheduledTasksPageServices,
  options: { openDetail: (id: string) => void },
): ScheduledTasksPageVM {
  return {
    list: new ScheduledTasksListVM({ client: services.client }),
    openDetail: options.openDetail,
  };
}

export interface ScheduledTaskPageVM {
  /** The detail ViewModel of the task the page shows (a new one per task id). */
  detail: Accessor<ScheduledTaskDetailVM>;
}

export function createScheduledTaskPageVM(
  services: ScheduledTasksPageServices,
  options: { taskId: Accessor<string> },
): ScheduledTaskPageVM {
  const detail = createMemo(
    () => new ScheduledTaskDetailVM({ client: services.client, taskId: options.taskId() }),
  );
  return { detail };
}
