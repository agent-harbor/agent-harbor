/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Session, TaskSessionInfo } from '../api.js';

export interface ResolveSelectedLeafSessionInput {
  /** Logical task id from the route. This must not be used as a session id unless it exists in the DAG. */
  taskId: string | undefined;
  /** Sessions belonging to the task, including DAG parent metadata. */
  sessions: TaskSessionInfo[];
  /** Current UI selection, when the user focused a session in the task DAG. */
  selectedSessionId?: string | null;
}

export interface BuildStandaloneSessionDagInput {
  /** Historical `/tasks/:id` route id that may actually name a standalone session. */
  routeSessionId: string | undefined;
  /** Sessions visible to the current tenant from `GET /sessions`. */
  sessions: Session[];
}

// `finished` (work ended, resources still held) and `reclaimed` (resources
// released) are the resource-axis terminal states added in M3 of
// `milestones/2026-10-01-agentic-ux-improvements.milestones.org`. Both are
// terminal; a status missing from a terminal list is a session the UI treats as
// still going for ever. Mirrors `SessionStatus::is_terminal`
// (`crates/ah-rest-api-contract/src/types.rs`).
const TERMINAL_STATUSES = new Set([
  'stopped',
  'interrupted',
  'completed',
  'failed',
  'cancelled',
  'finished',
  'reclaimed',
]);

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

/**
 * Builds a task-session-shaped DAG for standalone session routes.
 *
 * `GET /tasks/{id}/sessions` is intentionally empty when the route id is a
 * raw session id, but remote VM/devcontainer launches can still register child
 * sessions through `parentSessionIds`. Task Details uses this fallback DAG for
 * session-scoped UI such as file inspection and the session selector without
 * treating the route as a logical task for task-scoped polling.
 */
export function buildStandaloneSessionDagFromSessionList(
  input: BuildStandaloneSessionDagInput,
): TaskSessionInfo[] {
  const routeSessionId = input.routeSessionId?.trim();
  if (!routeSessionId) return [];

  const byId = new Map(input.sessions.map(session => [session.id, session]));
  const childrenByParent = new Map<string, Session[]>();

  for (const session of input.sessions) {
    for (const parentId of sessionParentIds(session)) {
      const children = childrenByParent.get(parentId) ?? [];
      children.push(session);
      childrenByParent.set(parentId, children);
    }
  }

  const included = new Map<string, TaskSessionInfo>();
  const stack: string[] = [routeSessionId];
  const seen = new Set<string>();

  while (stack.length > 0) {
    const id = stack.pop()!;
    if (seen.has(id)) continue;
    seen.add(id);

    const session = byId.get(id);
    if (session) {
      included.set(id, toTaskSessionInfo(session));
    }

    for (const child of childrenByParent.get(id) ?? []) {
      stack.push(child.id);
    }
  }

  return [...included.values()].sort((a, b) => sessionTimestamp(a) - sessionTimestamp(b));
}

function sessionParentIds(session: Session): string[] {
  const parents = session.parentSessionIds ?? [];
  return session.continuesFrom ? [...parents, session.continuesFrom] : parents;
}

function toTaskSessionInfo(session: Session): TaskSessionInfo {
  const info: TaskSessionInfo = {
    id: session.id,
    status: session.status,
    started_at: session.createdAt,
    prompt: session.prompt,
  };
  if (session.handle !== undefined) {
    info.handle = session.handle;
  }
  if (session.parentSessionIds !== undefined) {
    info.parentSessionIds = session.parentSessionIds;
  }
  if (session.continuesFrom !== undefined) {
    info.continuesFrom = session.continuesFrom;
  }
  if (session.forkedFrom !== undefined) {
    info.forkedFrom = session.forkedFrom;
  }
  if (session.agentharborfsBranchId !== undefined) {
    info.agentharborfsBranchId = session.agentharborfsBranchId;
  }
  if (session.baseSnapshot !== undefined) {
    info.baseSnapshot = session.baseSnapshot;
  }
  if (session.startingPointSelection !== undefined) {
    info.startingPointSelection = session.startingPointSelection;
  }
  if (session.headSnapshot !== undefined) {
    info.headSnapshot = session.headSnapshot;
  }
  if (session.startingPointFallbackReason !== undefined) {
    info.startingPointFallbackReason = session.startingPointFallbackReason;
  }
  return info;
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
