/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { TaskSessionInfo } from '../api.js';

export interface ResolveSelectedLeafSessionInput {
  /** Logical task id from the route. This must not be used as a session id unless it exists in the DAG. */
  taskId: string | undefined;
  /** Sessions belonging to the task, including DAG parent metadata. */
  sessions: TaskSessionInfo[];
  /** Current UI selection, when the user focused a session in the task DAG. */
  selectedSessionId?: string | null;
}

const TERMINAL_STATUSES = new Set(['stopped', 'completed', 'failed', 'cancelled']);

function sessionTimestamp(session: TaskSessionInfo): number {
  const raw = session.ended_at ?? session.started_at;
  const parsed = raw ? Date.parse(raw) : Number.NaN;
  return Number.isNaN(parsed) ? 0 : parsed;
}

function parentIdsFor(session: TaskSessionInfo): string[] {
  const parents = session.parentSessionIds ?? [];
  return session.continuesFrom ? [...parents, session.continuesFrom] : parents;
}

function preferSession(a: TaskSessionInfo, b: TaskSessionInfo): TaskSessionInfo {
  const aActive = !TERMINAL_STATUSES.has(a.status);
  const bActive = !TERMINAL_STATUSES.has(b.status);
  if (aActive !== bActive) {
    return aActive ? a : b;
  }

  return sessionTimestamp(a) >= sessionTimestamp(b) ? a : b;
}

/**
 * Resolves the session that Task Details should use for session-scoped actions.
 *
 * Task Details is routed by logical task id, but prompt/stop/SSE endpoints are
 * session scoped. This helper resolves the currently selected session to a leaf
 * descendant so actions target active work rather than the task id or an
 * intermediate parent session.
 */
export function resolveSelectedLeafSessionId(
  input: ResolveSelectedLeafSessionInput,
): string | null {
  if (input.sessions.length === 0) {
    return null;
  }

  const byId = new Map(input.sessions.map(session => [session.id, session]));
  const childrenByParent = new Map<string, TaskSessionInfo[]>();

  for (const session of input.sessions) {
    for (const parentId of parentIdsFor(session)) {
      const children = childrenByParent.get(parentId) ?? [];
      children.push(session);
      childrenByParent.set(parentId, children);
    }
  }

  const explicitSelection =
    input.selectedSessionId && byId.has(input.selectedSessionId)
      ? input.selectedSessionId
      : undefined;
  const routeSession = input.taskId && byId.has(input.taskId) ? input.taskId : undefined;
  const rootId = explicitSelection ?? routeSession;

  const candidates =
    rootId !== undefined
      ? leafDescendants(rootId, childrenByParent, byId)
      : input.sessions.filter(session => !childrenByParent.has(session.id));

  const fallbackCandidates = candidates.length > 0 ? candidates : input.sessions;
  return fallbackCandidates.reduce(preferSession).id;
}

function leafDescendants(
  rootId: string,
  childrenByParent: Map<string, TaskSessionInfo[]>,
  byId: Map<string, TaskSessionInfo>,
): TaskSessionInfo[] {
  const root = byId.get(rootId);
  if (!root) {
    return [];
  }

  const leaves: TaskSessionInfo[] = [];
  const stack = [root];
  const seen = new Set<string>();

  while (stack.length > 0) {
    const current = stack.pop()!;
    if (seen.has(current.id)) {
      continue;
    }
    seen.add(current.id);

    const children = childrenByParent.get(current.id) ?? [];
    if (children.length === 0) {
      leaves.push(current);
      continue;
    }

    stack.push(...children);
  }

  return leaves;
}
