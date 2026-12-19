/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import type { TaskSessionsResponse } from '~/lib/api';
import {
  isSessionlessTask,
  isTaskDetailsRouteResolving,
  resolveTaskScopedRouteId,
} from '../task-details-task-scope-vm';

function taskSessions(sessions: TaskSessionsResponse['sessions']): TaskSessionsResponse {
  return {
    task_id: 'task-1',
    sessions,
    total: sessions.length,
  };
}

describe('resolveTaskScopedRouteId', () => {
  it('waits until task-session route resolution completes', () => {
    expect(
      resolveTaskScopedRouteId({
        routeId: 'session-1',
        taskSessions: undefined,
        taskSessionsLoading: true,
      }),
    ).toBeUndefined();
  });

  it('keeps standalone session routes out of task-scoped polling', () => {
    expect(
      resolveTaskScopedRouteId({
        routeId: 'session-1',
        taskSessions: null,
        taskSessionsLoading: false,
      }),
    ).toBeUndefined();

    expect(
      resolveTaskScopedRouteId({
        routeId: 'session-1',
        taskSessions: taskSessions([]),
        taskSessionsLoading: false,
      }),
    ).toBeUndefined();
  });

  it('returns the route id after the task DAG endpoint confirms a logical task', () => {
    expect(
      resolveTaskScopedRouteId({
        routeId: 'task-1',
        taskSessions: taskSessions([
          {
            id: 'session-1',
            status: 'running',
            started_at: '2026-06-26T00:00:00Z',
          },
        ]),
        taskSessionsLoading: false,
      }),
    ).toBe('task-1');
  });
});

describe('isTaskDetailsRouteResolving', () => {
  it('keeps standalone session routes in loading state until session fallback settles', () => {
    expect(
      isTaskDetailsRouteResolving({
        hasResolvedTask: false,
        clientMounted: true,
        taskSessionsLoading: false,
        standaloneSessionId: 'standalone-session',
        standaloneSessionLoading: false,
        standaloneSessionSettled: false,
        focusedSessionId: undefined,
        focusedSessionLoading: false,
        focusedSessionSettled: false,
      }),
    ).toBe(true);
  });

  it('renders not found only after task and standalone session lookups settle empty', () => {
    expect(
      isTaskDetailsRouteResolving({
        hasResolvedTask: false,
        clientMounted: true,
        taskSessionsLoading: false,
        standaloneSessionId: 'missing-session',
        standaloneSessionLoading: false,
        standaloneSessionSettled: true,
        focusedSessionId: undefined,
        focusedSessionLoading: false,
        focusedSessionSettled: false,
      }),
    ).toBe(false);
  });

  it('stops reporting loading once task details are available', () => {
    expect(
      isTaskDetailsRouteResolving({
        hasResolvedTask: true,
        clientMounted: true,
        taskSessionsLoading: true,
        standaloneSessionId: 'standalone-session',
        standaloneSessionLoading: true,
        standaloneSessionSettled: false,
        focusedSessionId: 'standalone-session',
        focusedSessionLoading: true,
        focusedSessionSettled: false,
      }),
    ).toBe(false);
  });

  it('keeps SSR and first hydration render on the non-terminal loading fallback', () => {
    expect(
      isTaskDetailsRouteResolving({
        hasResolvedTask: false,
        clientMounted: false,
        taskSessionsLoading: true,
        standaloneSessionId: 'standalone-session',
        standaloneSessionLoading: true,
        standaloneSessionSettled: false,
        focusedSessionId: undefined,
        focusedSessionLoading: false,
        focusedSessionSettled: false,
      }),
    ).toBe(true);
  });
});

// TDP-AREQ22, "A request with no session": the server answers the task-sessions
// read with no sessions both for a task with none and for a standalone
// session's id; only the session read tells them apart.
describe('isSessionlessTask', () => {
  const settled = {
    routeId: 'task-1',
    taskSessions: taskSessions([]),
    taskSessionsLoading: false,
    standaloneSessionLoading: false,
  };

  it('is a task with no session when the route id is no session', () => {
    expect(isSessionlessTask({ ...settled, standaloneSession: null })).toBe(true);
  });

  it('is a standalone session when the route id resolves as one', () => {
    expect(isSessionlessTask({ ...settled, standaloneSession: { id: 'task-1' } })).toBe(false);
  });

  it('decides nothing while either read is in flight', () => {
    expect(isSessionlessTask({ ...settled, standaloneSession: undefined })).toBe(false);
    expect(
      isSessionlessTask({ ...settled, standaloneSession: null, standaloneSessionLoading: true }),
    ).toBe(false);
    expect(
      isSessionlessTask({ ...settled, standaloneSession: null, taskSessionsLoading: true }),
    ).toBe(false);
  });

  it('is not a task with no session once the task has sessions, or is not found', () => {
    expect(
      isSessionlessTask({
        ...settled,
        standaloneSession: null,
        taskSessions: taskSessions([
          { id: 'session-1', status: 'running', started_at: '2026-06-26T00:00:00Z' },
        ]),
      }),
    ).toBe(false);
    expect(isSessionlessTask({ ...settled, standaloneSession: null, taskSessions: null })).toBe(
      false,
    );
  });
});
