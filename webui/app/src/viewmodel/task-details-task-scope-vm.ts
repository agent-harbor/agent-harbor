/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { TaskSessionsResponse } from '../lib/api';

export interface TaskDetailsTaskScopeInput {
  routeId: string | undefined;
  taskSessions: TaskSessionsResponse | null | undefined;
  taskSessionsLoading: boolean;
}

/**
 * Returns the route id only after the task-session DAG endpoint confirms that
 * the route represents a logical task. Standalone session routes share the
 * `/tasks/:id` WebUI path for historical reasons, but must not keep polling
 * task-scoped REST endpoints once the route has resolved as session-scoped.
 */
export function resolveTaskScopedRouteId(input: TaskDetailsTaskScopeInput): string | undefined {
  if (!input.routeId || input.taskSessionsLoading) return undefined;
  const sessions = input.taskSessions?.sessions ?? [];
  return sessions.length > 0 ? input.routeId : undefined;
}
