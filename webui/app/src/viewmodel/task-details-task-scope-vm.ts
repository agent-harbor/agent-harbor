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

export interface SessionlessTaskInput {
  routeId: string | undefined;
  taskSessions: TaskSessionsResponse | null | undefined;
  taskSessionsLoading: boolean;
  /** `GET /sessions/{routeId}`: the session, `null` once it failed, `undefined` before. */
  standaloneSession: unknown;
  standaloneSessionLoading: boolean;
}

/**
 * Whether the route names a task that has no session yet, such as one whose
 * only content is a human-response wait's feedback request (TDP-AREQ22, "A
 * request with no session"; ah-manager-questions q6). The server answers `GET
 * /tasks/{id}/sessions` with no sessions both for such a task and for a
 * standalone session's id; only the session read tells them apart: a
 * standalone session resolves, a task with no session does not. False while
 * either read is still in flight.
 */
export function isSessionlessTask(input: SessionlessTaskInput): boolean {
  if (!input.routeId || input.taskSessionsLoading || input.standaloneSessionLoading) return false;
  if (!input.taskSessions || input.taskSessions.sessions.length > 0) return false;
  return input.standaloneSession === null;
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
