/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Scheduled Tasks pages' live services: the REST client.
 */

import { API_BASE_URL } from '../../lib/scheduled-tasks-base-url';
import { ScheduledTasksClient } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';
import type { ScheduledTasksPageServices } from './services';

export function createLiveScheduledTasksPageServices(): ScheduledTasksPageServices {
  return { client: new ScheduledTasksClient({ baseUrl: API_BASE_URL }) };
}
