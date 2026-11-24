/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Org & Heartbeat page's live services: the REST client's catalog and
 * org-chart reads, and the scheduled-tasks client ("Run Now").
 */

import { apiClient } from '../../lib/api';
import { API_BASE_URL } from '../../lib/scheduled-tasks-base-url';
import { ScheduledTasksClient } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';
import type { OrgChartApi, OrgChartScheduler } from '../../viewmodel/org-chart-vm';

export interface OrgChartPageServices {
  api: OrgChartApi;
  /** A scheduler per page (the route builds one with each view-model). */
  scheduler: () => OrgChartScheduler;
}

export function createLiveOrgChartPageServices(): OrgChartPageServices {
  return {
    api: apiClient,
    scheduler: () => new ScheduledTasksClient({ baseUrl: API_BASE_URL }),
  };
}
