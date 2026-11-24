/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Scheduled Tasks pages (the list at `/scheduled-tasks` and one
 * task at `/scheduled-tasks/<id>`) are given (WTA-AREQ4): the scheduled-task
 * client the list and detail ViewModels call. The live set is the REST client;
 * a story or test supplies a stand-in.
 */

import type { ScheduledTasksListClient } from '@agent-harbor/webui-shared/viewmodel/scheduled-tasks-list-vm';
import type { ScheduledTasksDetailClient } from '@agent-harbor/webui-shared/viewmodel/scheduled-task-detail-vm';

export type ScheduledTasksClientPort = ScheduledTasksListClient & ScheduledTasksDetailClient;

export interface ScheduledTasksPageServices {
  client: ScheduledTasksClientPort;
}
