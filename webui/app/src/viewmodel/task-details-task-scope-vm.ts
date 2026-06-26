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

export interface TaskDetailsRouteResolutionInput {
  hasResolvedTask: boolean;
  clientMounted: boolean;
  taskSessionsLoading: boolean;
  standaloneSessionId: string | undefined;
  standaloneSessionLoading: boolean;
  standaloneSessionSettled: boolean;
  focusedSessionId: string | undefined;
  focusedSessionLoading: boolean;
  focusedSessionSettled: boolean;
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

/**
 * Returns true while the `/tasks/:id` page is still deciding whether the route
 * id names a logical task or a standalone session. A missing task-session DAG
 * is not enough to render a terminal "Task not found" state because standalone
 * sessions are resolved through `/sessions/:id` as a fallback.
 */
export function isTaskDetailsRouteResolving(input: TaskDetailsRouteResolutionInput): boolean {
  if (input.hasResolvedTask) return false;
  if (!input.clientMounted) return true;
  if (input.taskSessionsLoading) return true;
  if (input.standaloneSessionId) {
    return input.standaloneSessionLoading || !input.standaloneSessionSettled;
  }
  if (input.focusedSessionId) {
    return input.focusedSessionLoading || !input.focusedSessionSettled;
  }
  return false;
}
